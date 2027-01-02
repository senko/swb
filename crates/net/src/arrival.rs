//! [`OnArrival`]: what the sender of a request wants done with the response on the network thread,
//! before its completion waits for the page (ADR 0081): the page can be in a long task, and the
//! work of other threads on the response starts without it.

use std::sync::Arc;

use crate::response::Response;

/// A function that the [`Loader`](crate::Loader) calls once with a whole response, on the network
/// thread that read it. It may take the body. It must not block: the thread fetches nothing
/// meanwhile. The times of the request ([`Timing`](crate::Timing)) end before it.
#[derive(Clone)]
pub struct OnArrival(Arc<dyn Fn(&mut Response) + Send + Sync>);

impl OnArrival {
    /// Wraps `function`.
    pub fn new(function: impl Fn(&mut Response) + Send + Sync + 'static) -> OnArrival {
        OnArrival(Arc::new(function))
    }

    pub(crate) fn call(&self, response: &mut Response) {
        (self.0)(response);
    }
}

/// Two are equal only if they are the same object (a [`Request`](crate::Request) is compared by
/// value otherwise).
impl PartialEq for OnArrival {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for OnArrival {}

impl std::fmt::Debug for OnArrival {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OnArrival")
    }
}
