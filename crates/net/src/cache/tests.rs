//! Tests of the tables of the cache; the behaviour for requests is in `cached/tests.rs`.

use url::Url;

use super::*;
use crate::request::Destination;

fn key(url: &str) -> CacheKey {
    let mut request = Request::get(Url::parse(url).unwrap(), Destination::Image);
    request.partition = Some(CachePartition::new("https://top.test", "https://top.test"));
    CacheKey::of(&request).unwrap()
}

fn stored(length: usize, request_time: u64) -> Arc<Stored> {
    Arc::new(Stored {
        status: 200,
        headers: [("Cache-Control", "max-age=9")].into_iter().collect(),
        body: vec![0; length].into(),
        coded: 0,
        request_time,
        response_time: request_time,
        varied: Headers::new(),
    })
}

fn cache(memory: usize, entry: usize) -> Arc<HttpCache> {
    Arc::new(HttpCache::new(CacheLimits {
        memory,
        entry,
        copies: 0,
    }))
}

fn url(n: usize) -> String {
    format!("https://a.test/{n}")
}

#[test]
fn the_least_recently_used_response_goes_first() {
    let cost = stored(1000, 0).cost(&Url::parse(&url(0)).unwrap());
    let cache = cache(3 * cost, 2000);
    let store = |n, length| cache.begin(key(&url(n))).store(stored(length, 0));
    let has = |n| cache.find(&key(&url(n)), &Headers::new()).is_some();
    for n in 0..3 {
        store(n, 1000);
    }
    assert!(has(0));
    store(3, 1000);
    assert_eq!([has(0), has(1), has(2), has(3)], [true, false, true, true]);
    assert_eq!(cache.usage(), (3, 3 * cost));
    // Another response for the same key takes its place; one that is too large only removes it.
    store(0, 10);
    assert_eq!(cache.usage(), (3, 3 * cost - 990));
    store(0, 2001);
    assert!(!has(0));
    assert_eq!(cache.usage(), (2, 2 * cost));
}

/// The headers count for the limit of one response too.
#[test]
fn long_headers_are_too_large() {
    let cache = cache(1 << 20, 4000);
    let long = |length: usize| {
        let mut stored = Stored::clone(&stored(0, 0));
        stored.headers.append("X-A", "x".repeat(length));
        Arc::new(stored)
    };
    let flight = cache.begin(key(&url(0)));
    flight.store(long(2000));
    assert_eq!(cache.usage().0, 1);
    flight.store(long(4000));
    assert_eq!(cache.usage(), (0, 0));
}

/// A hostile page can store any number of responses: their number has a limit too, and nothing of
/// those that went stays.
#[test]
fn many_empty_responses_stay_in_the_limit() {
    let cache = cache(4 << 20, 1 << 20);
    for n in 0..100_000 {
        cache.begin(key(&url(n))).store(stored(0, 0));
    }
    let (entries, bytes) = cache.usage();
    assert!(
        (1000..6000).contains(&entries) && bytes <= 4 << 20,
        "{entries} {bytes}"
    );
    assert_eq!(cache.memory().tables(), [entries, entries, 0]);
}

/// A change of the resource counts for the requests in flight, in each variant, and only for
/// its own partition.
#[test]
fn a_change_reaches_the_requests_in_flight() {
    let cache = cache(1 << 20, 1 << 10);
    let here = key("https://a.test/");
    let mut frame = here.clone();
    frame.variant.frame_document = true;
    let mut other = here.clone();
    other.resource = Arc::new(Resource {
        partition: CachePartition::new("https://b.test", "https://a.test"),
        ..Resource::clone(&here.resource)
    });
    let keys = [&here, &frame, &other];
    let has = || keys.map(|key| cache.find(key, &Headers::new()).is_some());
    let flights = keys.map(|key| cache.begin(key.clone()));
    cache.invalidate(&here);
    let later = cache.begin(here.clone());
    for flight in &flights {
        flight.store(stored(1, 0));
    }
    assert_eq!(has(), [false, false, true]);
    later.store(stored(1, 0));
    flights[1].store(stored(1, 0));
    assert_eq!(has(), [true, false, true]);
    cache.invalidate(&frame);
    assert_eq!(has(), [false, false, true]);
    drop((flights, later));
    assert_eq!(cache.memory().tables(), [1, 1, 0]);
}

/// Of two requests at once the later one counts, also if its response comes first.
#[test]
fn a_slow_request_does_not_replace_a_later_response() {
    let cache = cache(1 << 20, 1 << 10);
    let here = key("https://a.test/");
    cache.begin(here.clone()).store(stored(2, 50));
    cache.begin(here.clone()).store(stored(1, 49));
    let found = cache.find(&here, &Headers::new()).unwrap();
    assert_eq!(found.stored.request_time, 50);
    cache.begin(here.clone()).store(stored(3, 50));
    let found = cache.find(&here, &Headers::new()).unwrap();
    assert_eq!(found.stored.body.len(), 3);
}
