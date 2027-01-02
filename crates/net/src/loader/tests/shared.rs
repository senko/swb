//! Shared downloads (`loader/share.rs`, ADR 0084): who may follow, and what a follower gets.

use super::*;
use crate::request::{CredentialsMode, RedirectMode};

/// Counts its requests and answers with the path, 100 times, and `Access-Control-Allow-Origin:
/// *`. `/block` waits for `release`, `/fail` fails, `/redirect` goes to `/ab`, `/part` to `/ab#own`
/// and `/away` to another origin; a preflight is refused.
struct CountingFetcher {
    count: AtomicUsize,
    release: Mutex<Receiver<()>>,
}

impl Fetcher for CountingFetcher {
    fn fetch(&self, request: &Request) -> Result<Response, NetError> {
        self.count.fetch_add(1, Ordering::SeqCst);
        let path = request.url.path();
        let (status, location) = match path {
            "/block" => {
                let _ = self.release.lock().unwrap().recv();
                (200, None)
            }
            "/fail" => return Err(NetError::ConnectionFailed("no".to_string())),
            "/redirect" => (302, Some("/ab")),
            "/part" => (302, Some("/ab#own")),
            "/away" => (302, Some("https://c.test/ab")),
            _ => (200, None),
        };
        let mut headers: Headers = [("X-Hidden", "1")].into_iter().collect();
        if request.method == crate::Method::Get {
            headers.append("Access-Control-Allow-Origin", "*");
        }
        if let Some(location) = location {
            headers.append("location", location);
        }
        Ok(Response {
            url: request.url.clone(),
            status,
            headers,
            body: path.repeat(100).into_bytes().into(),
            redirected: false,
        })
    }
}

struct Net {
    fetcher: Arc<CountingFetcher>,
    release: Sender<()>,
    loader: Loader,
}

impl Net {
    /// A loader with one worker for the page's requests.
    fn new() -> Net {
        let (release, receiver) = mpsc::channel();
        let fetcher = Arc::new(CountingFetcher {
            count: AtomicUsize::new(0),
            release: Mutex::new(receiver),
        });
        let loader = Loader::new(Arc::clone(&fetcher) as Arc<dyn Fetcher>, 1, no_notify());
        Net {
            fetcher,
            release,
            loader,
        }
    }

    fn next(&self) -> Completion {
        self.loader
            .recv_timeout(Duration::from_secs(30))
            .expect("a completion")
    }

    /// The requests to the server since the last call.
    fn requests(&self) -> usize {
        self.fetcher.count.swap(0, Ordering::SeqCst)
    }

    fn kept(&self) -> Arc<SharedDownload> {
        SharedDownload::kept(Reservation::new(self.loader.preload_budget(), 10).unwrap())
    }

    /// The preload of `request`, complete.
    fn preload(&self, mut request: Request) -> Arc<SharedDownload> {
        let download = self.kept();
        request.share = Some(Share::lead(&download));
        self.loader.start(request);
        let own = self.next();
        assert!(own.timing.is_none_or(|t| t.follows.is_none()));
        self.requests();
        download
    }

    fn is_idle(&self) -> bool {
        self.loader.unread_requests() == 0 && self.loader.tracked_requests() == 0
    }
}

/// A `cors` request of `https://b.test`.
fn cors(path: &str) -> Request {
    let mut request = request(path);
    request.initiator = Some(Url::parse("https://b.test/").unwrap().origin());
    request.mode = crate::RequestMode::Cors;
    request.credentials = CredentialsMode::SameOrigin;
    request
}

fn following(mut request: Request, download: &Arc<SharedDownload>) -> Request {
    request.share = Some(Share::follow(download));
    request
}

#[test]
fn a_kept_download_answers_one_later_request() {
    let net = Net::new();
    let download = net.kept();
    let mut leader = request("/ab#one");
    leader.share = Some(Share::lead(&download));
    let leader = net.loader.start(leader);
    // The owner of the preload gets no body: nobody could count it.
    assert_eq!(net.next().result.unwrap().body, [] as [u8; 0]);
    assert!(download.has_response());
    assert_eq!(net.loader.preload_budget().used(), 310);
    let id = net.loader.start(following(request("/ab#two"), &download));
    let taken = net.next();
    assert_eq!(taken.id, id);
    assert_eq!(taken.timing.unwrap().follows, Some(leader));
    let response = taken.result.unwrap();
    assert_eq!(response.body.len(), 300);
    assert_eq!(response.url.as_str(), "https://a.test/ab#two");
    assert_eq!((net.requests(), net.is_idle()), (1, true));
    assert_eq!(net.loader.preload_budget().used(), 10);
    // The second one finds nothing and asks the server.
    net.loader.start(following(request("/ab"), &download));
    let own = net.next();
    assert_eq!(own.result.unwrap().body.len(), 300);
    assert_eq!(own.timing.unwrap().follows, None);
    assert_eq!(net.requests(), 1);
    drop(download);
    assert_eq!(net.loader.preload_budget().used(), 0);
}

/// Whatever the document asked for: a request that differs in what the checks of the response
/// depend on is fetched, and the response stays for the right one.
#[test]
fn a_follower_has_the_terms_of_the_leader() {
    type Change = fn(&mut Request);
    let net = Net::new();
    let changes: &[(&str, Change)] = &[
        ("mode", |r| r.mode = crate::RequestMode::NoCors),
        ("credentials", |r| r.credentials = CredentialsMode::Include),
        ("origin", |r| {
            r.initiator = Some(Url::parse("https://other.test/").unwrap().origin());
        }),
        ("no origin", |r| r.initiator = None),
        ("site for cookies", |r| {
            r.site_for_cookies = Some(Url::parse("https://other.test/").unwrap().origin());
        }),
        ("destination", |r| r.destination = Destination::Script),
        ("query", |r| r.url.set_query(Some("q"))),
        ("method", |r| r.method = crate::Method::Post),
        ("body", |r| r.body = Some(Vec::new())),
        ("event stream", |r| r.event_stream = true),
    ];
    for (name, change) in changes {
        let download = net.preload(cors("/ab"));
        let mut follower = following(cors("/ab"), &download);
        change(&mut follower);
        net.loader.start(follower);
        let _ = net.next();
        assert!(net.requests() > 0, "{name}");
        net.loader.start(following(cors("/ab"), &download));
        assert!(net.next().result.is_ok());
        assert_eq!(net.requests(), 0, "{name}: the response stays");
    }
    // Another document.
    let download = net.preload(cors("/ab"));
    let client = net.loader.new_client();
    net.loader
        .start_for(client, following(cors("/ab"), &download));
    let _ = net.next();
    assert_eq!(net.requests(), 1);
}

/// A server that does not know the headers of a request answers its preflight, and not the
/// preload for it.
#[test]
fn a_request_with_a_preflight_is_fetched() {
    let net = Net::new();
    let download = net.preload(cors("/ab"));
    let mut follower = following(cors("/ab"), &download);
    follower.headers.append("x-mine", "1");
    net.loader.start(follower);
    assert!(matches!(net.next().result, Err(NetError::Cors(_))));
    assert_eq!(net.requests(), 1, "the preflight");
    // The same header in a request to the own origin, whose preload stayed there.
    let own = |path| {
        let mut request = cors(path);
        request.initiator = Some(request.url.origin());
        request
    };
    for (path, requests) in [("/ab", 0), ("/away", 2)] {
        let download = net.preload(own(path));
        let mut follower = following(own(path), &download);
        follower.headers.append("x-mine", "1");
        net.loader.start(follower);
        let _ = net.next();
        assert_eq!(net.requests(), requests, "{path}");
    }
}

#[test]
fn a_script_sees_only_what_cors_shows() {
    let net = Net::new();
    for (mode, kind, status, length) in [
        (crate::RequestMode::Cors, ResponseKind::Cors, 200, 300),
        (crate::RequestMode::NoCors, ResponseKind::Opaque, 0, 0),
    ] {
        let build = || {
            let mut request = cors("/ab");
            request.mode = mode;
            request
        };
        let download = net.preload(build());
        let mut follower = following(build(), &download);
        follower.exposed_to_script = true;
        net.loader.start_api(follower);
        let taken = net.next();
        let response = taken.result.unwrap();
        assert_eq!((taken.kind, response.status), (kind, status));
        assert_eq!(response.body.len(), length);
        assert_eq!(response.headers.get("x-hidden"), None);
        assert_eq!(net.requests(), 0);
    }
}

/// The leader followed a redirect: a follower with another redirect mode gets what its own
/// request would have got.
#[test]
fn followers_keep_their_redirect_mode() {
    let net = Net::new();
    for (mode, path) in [
        (RedirectMode::Follow, "/redirect"),
        (RedirectMode::Error, "/redirect"),
        (RedirectMode::Manual, "/redirect"),
        (RedirectMode::Error, "/ab"),
        (RedirectMode::Manual, "/ab"),
    ] {
        let download = net.preload(cors(path));
        let mut follower = following(cors(path), &download);
        follower.redirect = mode;
        follower.exposed_to_script = true;
        let url = follower.url.clone();
        net.loader.start_api(follower);
        let taken = net.next();
        assert_eq!(net.requests(), 0);
        match (mode, path) {
            (RedirectMode::Error, "/redirect") => {
                assert!(matches!(taken.result, Err(NetError::Blocked(_))));
            }
            (RedirectMode::Manual, "/redirect") => {
                let response = taken.result.unwrap();
                assert_eq!(taken.kind, ResponseKind::OpaqueRedirect);
                assert_eq!((response.status, response.redirected), (0, false));
                assert_eq!((response.url, response.body.len()), (url, 0));
            }
            _ => assert_eq!(taken.result.unwrap().status, 200),
        }
    }
    // The preload failed, maybe after a redirect: only the request itself can tell.
    for (mode, requests) in [(RedirectMode::Follow, 0), (RedirectMode::Manual, 1)] {
        let download = net.preload(cors("/fail"));
        let mut follower = following(cors("/fail"), &download);
        follower.redirect = mode;
        net.loader.start(follower);
        assert!(net.next().result.is_err());
        assert_eq!(net.requests(), requests);
    }
}

/// A follower has its own fragment, also after a redirect, unless the `Location` has one.
#[test]
fn followers_keep_their_fragment() {
    let net = Net::new();
    for (path, leader, follower, url) in [
        ("/redirect", "#a", "#b", "https://a.test/ab#b"),
        ("/redirect", "#a", "", "https://a.test/ab"),
        ("/redirect", "", "#b", "https://a.test/ab#b"),
        ("/part", "#a", "#b", "https://a.test/ab#own"),
        ("/part", "", "#b", "https://a.test/ab#own"),
        ("/ab", "#a", "#b", "https://a.test/ab#b"),
    ] {
        let download = net.preload(cors(&format!("{path}{leader}")));
        let request = cors(&format!("{path}{follower}"));
        net.loader.start(following(request, &download));
        assert_eq!(net.next().result.unwrap().url.as_str(), url);
        assert_eq!(net.requests(), 0);
    }
}

/// The followers wait without a worker. Each gets the whole body, also when the handler of the
/// leading request takes its own.
#[test]
fn followers_of_a_running_download_hold_no_worker() {
    let net = Net::new();
    let download = SharedDownload::passing();
    let taken = Arc::new(AtomicUsize::new(0));
    let takes_body = |count: &Arc<AtomicUsize>| {
        let count = Arc::clone(count);
        Some(OnArrival::new(move |response| {
            count.fetch_add(std::mem::take(&mut response.body).len(), Ordering::SeqCst);
        }))
    };
    let mut leader = cors("/block");
    leader.share = Some(Share::lead(&download));
    leader.on_arrival = takes_body(&taken);
    net.loader.start(leader);
    let incoming = Incoming::new(None);
    let mut script = following(cors("/block"), &download);
    script.exposed_to_script = true;
    script.incoming = Some(Arc::clone(&incoming));
    let streamed = net.loader.start_api(script);
    let mut parsed = following(cors("/block"), &download);
    parsed.on_arrival = takes_body(&taken);
    net.loader.start(parsed);
    let whole = net.loader.start(following(cors("/block"), &download));
    assert!(net.loader.try_recv().is_none());
    assert_eq!(net.loader.unread_requests(), 4);
    net.release.send(()).unwrap();
    let mut done: HashMap<RequestId, Response> = HashMap::new();
    for _ in 0..4 {
        let completion = net.next();
        done.insert(completion.id, completion.result.unwrap());
    }
    assert_eq!(done[&whole].body.len(), 600);
    assert_eq!(done[&streamed].body, [] as [u8; 0]);
    assert_eq!(taken.load(Ordering::SeqCst), 1200);
    wait_for("the body", || incoming.end() == Some(BodyEnd::Complete));
    assert_eq!(incoming.available(incoming.open_cursor()), 600);
    assert_eq!(net.requests(), 1);
    wait_for("no request", || net.is_idle());
    // It was not kept.
    net.loader.start(following(cors("/block"), &download));
    net.release.send(()).unwrap();
    assert!(net.next().result.is_ok());
    assert_eq!(net.requests(), 1);
}

/// A body that does not fit in the budget of its follower fails, and nothing waits for room: the
/// thread that takes the preload is the one that could make it.
#[test]
fn the_budget_of_a_follower_counts() {
    let net = Net::new();
    for streams in [false, true] {
        let download = net.preload(cors("/ab"));
        let budget = ByteBudget::new(200);
        let mut follower = following(cors("/ab"), &download);
        follower.reservation = Reservation::new(&budget, 50);
        follower.incoming = streams.then(|| Incoming::new(None));
        net.loader.start_api(follower);
        let result = net.next().result;
        assert!(matches!(result, Err(NetError::OverBudget { limit: 200 })));
        assert_eq!((budget.used(), net.requests()), (0, 0));
    }
}

/// A response that does not fit in the memory of the preloads is dropped, and its use is
/// fetched.
#[test]
fn a_full_budget_drops_the_response() {
    let net = Net::new();
    let budget = ByteBudget::new(320);
    let keep = |net: &Net| {
        let download = SharedDownload::kept(Reservation::new(&budget, 10).unwrap());
        let mut leader = request("/ab");
        leader.share = Some(Share::lead(&download));
        net.loader.start(leader);
        assert_eq!(net.next().result.unwrap().status, 200);
        download
    };
    let first = keep(&net);
    let second = keep(&net);
    assert_eq!((first.has_response(), second.has_response()), (true, false));
    assert_eq!(budget.used(), 320);
    net.requests();
    net.loader.start(following(request("/ab"), &second));
    assert_eq!(net.next().result.unwrap().body.len(), 300);
    assert_eq!(net.requests(), 1);
}

#[test]
fn followers_of_a_download_that_ends_early_go_on() {
    let net = Net::new();
    // A failure goes to all.
    let download = net.preload(request("/fail"));
    net.loader.start(following(request("/fail"), &download));
    assert!(net.next().result.is_err());
    assert_eq!(net.requests(), 0);
    let block = || {
        let id = net.loader.start(request("/block"));
        wait_for("the worker", || running(&net.loader, id));
        id
    };
    let pair = |client| {
        let download = net.kept();
        let mut leader = request("/x");
        leader.share = Some(Share::lead(&download));
        let leader = net.loader.start_for(client, leader);
        let follower = net
            .loader
            .start_for(client, following(request("/x"), &download));
        (leader, follower)
    };
    // The leader alone is cancelled in the queue: the follower is fetched.
    block();
    let (leader, follower) = pair(NO_CLIENT);
    net.loader.cancel(leader);
    net.release.send(()).unwrap();
    assert!(net.next().result.is_ok());
    let first = net.next();
    assert_eq!(first.id, leader);
    assert!(matches!(first.result, Err(NetError::Aborted)));
    let second = net.next();
    assert_eq!(
        (second.id, second.result.unwrap().body.len()),
        (follower, 200)
    );
    // Both are.
    block();
    let client = net.loader.new_client();
    pair(client);
    net.loader.cancel_client(client);
    net.release.send(()).unwrap();
    assert!(net.next().result.is_ok());
    for _ in 0..2 {
        assert!(matches!(net.next().result, Err(NetError::Aborted)));
    }
    // A follower alone: the response of a kept download is used up.
    let blocker = net.kept();
    let mut leader = request("/block");
    leader.share = Some(Share::lead(&blocker));
    net.loader.start(leader);
    let follower = net.loader.start(following(request("/block"), &blocker));
    net.loader.cancel(follower);
    net.release.send(()).unwrap();
    assert!(net.next().result.is_ok());
    assert!(matches!(net.next().result, Err(NetError::Aborted)));
    // `cancel_all` drops both without a completion, and wakes the owner.
    let blocker = block();
    pair(NO_CLIENT);
    net.loader.cancel_all();
    net.release.send(()).unwrap();
    assert_eq!(net.next().id, blocker);
    wait_for("the queue", || net.is_idle());
    assert!(
        net.loader
            .try_recv()
            .is_some_and(|c| c.client == WAKE_CLIENT)
    );
}

/// A panic in the handler of a leading request is its own.
#[test]
fn a_handler_that_panics_fails_one_request() {
    let net = Net::new();
    let download = SharedDownload::passing();
    let mut leader = request("/block");
    leader.share = Some(Share::lead(&download));
    leader.on_arrival = Some(OnArrival::new(|_| panic!("test panic")));
    net.loader.start(leader);
    net.loader.start(following(request("/block"), &download));
    net.release.send(()).unwrap();
    assert!(matches!(net.next().result, Err(NetError::Internal(_))));
    assert_eq!(net.next().result.unwrap().body.len(), 600);
}
