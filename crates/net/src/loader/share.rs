//! [`SharedDownload`]: one download for several requests (ADR 0084).
//!
//! A preload (`link rel=preload`) and the request that uses it need one download. One request
//! *leads* ([`Share::lead`]): a worker fetches it. The others *follow* ([`Share::follow`]): they
//! never go to a worker. They wait in the `SharedDownload` without a thread, or take the response
//! that waits there, and complete with ids of their own.
//!
//! - **Who may follow.** The document chooses the requests that could share. The loader decides
//!   ([`SharedDownload::join`]): the client, the URL, the destination, the mode, the credentials,
//!   the origin and the site for cookies must be those of the leading request, so the response
//!   passed the checks that the follower's own fetch would make. What depends on the follower
//!   alone is checked for it: its redirect mode, a CORS preflight, and the filter of what a
//!   script sees ([`Outcome::serves`], [`crate::cors_fetch::with_redirect_mode`]).
//! - **A kept download** ([`SharedDownload::kept`], a preload) holds its response for one later
//!   follower, if the bytes fit in its [`Reservation`]. Its own completion has no body. Another
//!   download ([`SharedDownload::passing`]) is over when it completes.
//! - **A request that cannot follow is fetched as any other**: a download that is over, other
//!   terms, or a leader that was cancelled or had no memory left.
//!
//! **Locks.** The lock of a download is held for one look or change of its state; no code calls
//! out or takes another lock under it.
//!
//! <https://html.spec.whatwg.org/multipage/links.html#link-type-preload>

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use url::{Origin, Url};

use super::{ClientId, Completion, Job, RequestId};
use crate::budget::Reservation;
use crate::cors::{ResponseKind, needs_preflight};
use crate::error::NetError;
use crate::request::{CredentialsMode, Destination, RedirectMode, Request, RequestMode};
use crate::response::Response;
use crate::slow::Late;

/// A download that several requests share: see the module comment.
pub struct SharedDownload {
    /// The memory for the response of a kept download; `None` for a passing one.
    keep: Option<Arc<Reservation>>,
    /// Those of the leading request.
    terms: OnceLock<Terms>,
    /// The fragment of its URL.
    fragment: OnceLock<String>,
    state: Mutex<State>,
}

/// What a request must have in common with the one that it follows.
#[derive(Debug, PartialEq, Eq)]
struct Terms {
    client: ClientId,
    /// Without the fragment.
    url: Url,
    destination: Destination,
    mode: RequestMode,
    credentials: CredentialsMode,
    origin: Option<Origin>,
    site_for_cookies: Option<Origin>,
}

impl Terms {
    fn of(job: &Job) -> Terms {
        let request = &job.request;
        let mut url = request.url.clone();
        url.set_fragment(None);
        Terms {
            client: job.client,
            url,
            destination: request.destination,
            mode: request.mode,
            credentials: request.credentials,
            origin: request.initiator.clone(),
            site_for_cookies: request.site_for_cookies.clone(),
        }
    }
}

enum State {
    /// The leader has not completed; these jobs follow it.
    Loading(Vec<Job>),
    /// The response of a kept download that nobody took.
    Kept(Box<Outcome>),
    /// Nothing is left to take.
    Over,
}

/// What a download gave.
pub(super) struct Outcome {
    /// The leading request.
    pub(super) leader: RequestId,
    /// The fragment of its URL.
    pub(super) fragment: Option<String>,
    pub(super) result: Result<Response, NetError>,
    pub(super) kind: ResponseKind,
    pub(super) late: Option<Late>,
}

impl Outcome {
    fn duplicate(&self) -> Outcome {
        Outcome {
            leader: self.leader,
            fragment: self.fragment.clone(),
            result: match &self.result {
                Ok(response) => Ok(response.clone()),
                Err(error) => Err(error.duplicate()),
            },
            kind: self.kind,
            late: self.late,
        }
    }

    /// True if the outcome is the one that `request` would have had by itself. Else the request
    /// is fetched.
    pub(super) fn serves(&self, request: &Request) -> bool {
        match &self.result {
            // The server did not say that it accepts the headers of this request.
            Ok(_) => self.kind != ResponseKind::Cors || !needs_preflight(request),
            // These concern the leading request alone.
            Err(NetError::Aborted | NetError::OverBudget { .. } | NetError::Internal(_)) => false,
            // The failure can have come after a redirect, which this request does not follow.
            Err(_) => request.redirect != RedirectMode::Manual,
        }
    }
}

/// The requests that waited for a download, each with its copy of the outcome. A copy is made when
/// it is asked for, so that one that is used up at once (a text that is decoded) is gone before the
/// next.
pub(super) struct Followers {
    jobs: std::vec::IntoIter<Job>,
    outcome: Option<Outcome>,
}

impl Iterator for Followers {
    type Item = (Job, Outcome);

    fn next(&mut self) -> Option<(Job, Outcome)> {
        let job = self.jobs.next()?;
        let outcome = if self.jobs.len() == 0 {
            self.outcome.take()
        } else {
            self.outcome.as_ref().map(Outcome::duplicate)
        };
        Some((job, outcome?))
    }
}

/// What a follower meets.
pub(super) enum Joined {
    /// It waits for the leader.
    Waits,
    /// The response is there.
    Ready(Box<Job>, Box<Outcome>),
    /// The request goes its own way.
    Apart(Box<Job>),
}

impl SharedDownload {
    /// A download that keeps its response for one later request, in the memory of `memory`.
    pub fn kept(memory: Arc<Reservation>) -> Arc<SharedDownload> {
        SharedDownload::new(Some(memory))
    }

    /// A download that is over when its leading request completes.
    pub fn passing() -> Arc<SharedDownload> {
        SharedDownload::new(None)
    }

    fn new(keep: Option<Arc<Reservation>>) -> Arc<SharedDownload> {
        Arc::new(SharedDownload {
            keep,
            terms: OnceLock::new(),
            fragment: OnceLock::new(),
            state: Mutex::new(State::Loading(Vec::new())),
        })
    }

    /// True until the leading request completes.
    pub fn is_loading(&self) -> bool {
        matches!(*self.lock(), State::Loading(_))
    }

    /// True if a response waits for a follower.
    pub fn has_response(&self) -> bool {
        matches!(*self.lock(), State::Kept(_))
    }

    pub(super) fn is_kept(&self) -> bool {
        self.keep.is_some()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `job` leads the download.
    pub(super) fn begin(&self, job: &Job) {
        // A second leader would be a bug of the owner; the followers keep the first one's terms.
        let _ = self.terms.set(Terms::of(job));
        if let Some(fragment) = job.request.url.fragment() {
            let _ = self.fragment.set(fragment.to_owned());
        }
    }

    /// `job` follows the download, if its response can be the one of `job`.
    pub(super) fn join(&self, job: Job) -> Joined {
        if !job.request.can_follow() || self.terms.get() != Some(&Terms::of(&job)) {
            log::debug!("{} cannot share a download", job.request.url);
            return Joined::Apart(Box::new(job));
        }
        let mut state = self.lock();
        match std::mem::replace(&mut *state, State::Over) {
            State::Loading(mut waiting) => {
                waiting.push(job);
                *state = State::Loading(waiting);
                Joined::Waits
            }
            State::Kept(outcome) => {
                self.release();
                Joined::Ready(Box::new(job), outcome)
            }
            State::Over => Joined::Apart(Box::new(job)),
        }
    }

    /// The response left the download: its bytes no longer count here.
    fn release(&self) {
        if let Some(memory) = &self.keep {
            memory.set_response(0);
        }
    }

    /// The leading request completed with `completion`: the completion that its owner gets, and
    /// the followers with the result for them.
    pub(super) fn complete(&self, completion: Completion) -> (Completion, Option<Followers>) {
        let mut state = self.lock();
        let waiting = match std::mem::replace(&mut *state, State::Over) {
            State::Loading(waiting) => waiting,
            State::Kept(_) | State::Over => Vec::new(),
        };
        if waiting.is_empty() && self.keep.is_none() {
            return (completion, None);
        }
        let outcome = Outcome {
            leader: completion.id,
            fragment: self.fragment.get().cloned(),
            result: completion.result,
            kind: completion.kind,
            late: completion.late,
        };
        let own = match &outcome.result {
            Ok(response) if self.keep.is_some() => Ok(Response {
                url: response.url.clone(),
                status: response.status,
                headers: response.headers.clone(),
                body: Vec::new().into(),
                redirected: response.redirected,
            }),
            _ => outcome.duplicate().result,
        };
        let completion = Completion {
            result: own,
            ..completion
        };
        if waiting.is_empty() {
            let bytes = outcome.result.as_ref().map_or(0, |r| r.body.len());
            if self.keep.as_ref().is_some_and(|m| m.set_response(bytes)) {
                *state = State::Kept(Box::new(outcome));
            } else {
                log::warn!("the preloads hold too much memory: one of {bytes} bytes is dropped");
            }
            return (completion, None);
        }
        drop(state);
        let followers = Followers {
            jobs: waiting.into_iter(),
            outcome: Some(outcome),
        };
        (completion, Some(followers))
    }

    /// The leading request ended without a completion: its followers.
    pub(super) fn abandon(&self) -> Vec<Job> {
        match std::mem::replace(&mut *self.lock(), State::Over) {
            State::Loading(waiting) => waiting,
            State::Kept(_) | State::Over => Vec::new(),
        }
    }
}

impl fmt::Debug for SharedDownload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &*self.lock() {
            State::Loading(waiting) => format!("loading, {} wait", waiting.len()),
            State::Kept(_) => "kept".to_owned(),
            State::Over => "over".to_owned(),
        };
        f.debug_struct("SharedDownload")
            .field("keep", &self.keep.is_some())
            .field("terms", &self.terms.get())
            .field("fragment", &self.fragment.get())
            .field("state", &state)
            .finish()
    }
}

/// The part of a request in a [`SharedDownload`].
#[derive(Debug, Clone)]
pub struct Share {
    pub(super) download: Arc<SharedDownload>,
    pub(super) leads: bool,
}

impl Share {
    /// True for the request that the loader fetches.
    pub fn leads(&self) -> bool {
        self.leads
    }

    /// The request that the loader fetches, whole (not with [`Request::incoming`]). One request
    /// leads a download.
    pub fn lead(download: &Arc<SharedDownload>) -> Share {
        Share {
            download: Arc::clone(download),
            leads: true,
        }
    }

    /// A request that takes the response of the leading one.
    pub fn follow(download: &Arc<SharedDownload>) -> Share {
        Share {
            download: Arc::clone(download),
            leads: false,
        }
    }
}

/// Two are equal only if they are parts of the same download (a [`Request`] is compared by value
/// otherwise).
impl PartialEq for Share {
    fn eq(&self, other: &Self) -> bool {
        self.leads == other.leads && Arc::ptr_eq(&self.download, &other.download)
    }
}

impl Eq for Share {}
