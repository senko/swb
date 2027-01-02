//! Drives a headless browser through the automation protocol: the
//! senko.net fixture and local pages. Nothing uses the network.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

mod common;
use common::repo_root;

use std::sync::Arc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Value, json};
use swb_automation::{Client, ClientError, HeadlessBrowser, RpcError};
use swb_engine::{FontContext, Size};
use swb_net::{Fetcher, NetworkFetcher, ReplayFetcher};

const TIMEOUT: Duration = Duration::from_secs(30);

/// Starts a headless browser (1280×800, test fonts) on a free port on its
/// own thread. Returns the thread and the port.
fn spawn(fetcher: Arc<dyn Fetcher>) -> (JoinHandle<()>, u16) {
    spawn_with(fetcher, false)
}

/// [`spawn`] with the JavaScript setting of the session.
fn spawn_with(fetcher: Arc<dyn Fetcher>, javascript: bool) -> (JoinHandle<()>, u16) {
    let (sender, port) = mpsc::channel();
    // A page thread with the stack of swb's own (16 MiB), so that the page
    // may run scripts.
    let thread = thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let size = Size::new(1280.0, 800.0);
            let mut browser =
                HeadlessBrowser::new(fetcher, FontContext::for_tests(), size, 1.0, 0, true)
                    .unwrap();
            browser.page().set_javascript(javascript);
            sender.send(browser.port()).unwrap();
            browser.run();
        })
        .unwrap();
    (thread, port.recv().unwrap())
}

/// Starts a headless browser and connects a client.
fn start(fetcher: Arc<dyn Fetcher>) -> (Client, JoinHandle<()>) {
    let (thread, port) = spawn(fetcher);
    (Client::connect(port).unwrap(), thread)
}

fn stop(client: Client, thread: JoinHandle<()>) {
    client.close_browser().unwrap();
    thread.join().unwrap();
}

fn senko_net() -> (Client, JoinHandle<()>) {
    let fixture = ReplayFetcher::load(repo_root().join("fixtures/pages/senko-net")).unwrap();
    let (mut client, thread) = start(Arc::new(fixture));
    client.navigate("https://senko.net/").unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    (client, thread)
}

/// The box `[x, y, width, height]` of a node (`dom.box`), in document
/// coordinates.
fn rect(client: &mut Client, node: u64) -> [f64; 4] {
    let value = client.call("dom.box", json!({ "nodeId": node })).unwrap()["rect"].clone();
    std::array::from_fn(|i| value[i].as_f64().unwrap())
}

/// The viewport coordinates of the center of a node's box.
fn center(client: &mut Client, node: u64) -> (f32, f32) {
    let [x, y, width, height] = rect(client, node).map(|v| v as f32);
    let scroll_y = client.info().unwrap()["scroll"]["y"].as_f64().unwrap() as f32;
    (x + width / 2.0, y + height / 2.0 - scroll_y)
}

/// A fetcher that fails every request with a timeout after a delay.
struct Slow(Duration);

impl Fetcher for Slow {
    fn fetch(&self, _: &swb_net::Request) -> Result<swb_net::Response, swb_net::NetError> {
        thread::sleep(self.0);
        Err(swb_net::NetError::Timeout("slow".to_owned()))
    }
}

fn rpc_code(result: Result<Value, ClientError>) -> i64 {
    match result {
        Err(ClientError::Rpc(e)) => e.code,
        other => panic!("expected an RPC error, got {other:?}"),
    }
}

#[test]
fn loads_and_inspects_senko_net() {
    let (mut client, thread) = senko_net();
    let info = client.info().unwrap();
    assert_eq!(info["title"], "Senko's corner of the Web");
    assert_eq!(info["loadState"], "complete");
    assert_eq!(info["url"], "https://senko.net/");
    let links = client.query_selector_all("main a").unwrap();
    assert_eq!(links.len(), 28);
    let first = client.query_selector("p").unwrap().unwrap();
    assert_eq!(client.text(first).unwrap(), "Hey there!");
    let attributes = client
        .call("dom.attributes", json!({ "nodeId": links[0] }))
        .unwrap();
    assert_eq!(
        attributes["attributes"]["href"],
        "https://en.wikipedia.org/wiki/Zagreb"
    );
    let html = client
        .call("dom.outerHtml", json!({ "nodeId": links[0] }))
        .unwrap();
    assert_eq!(
        html["html"],
        "<a href=\"https://en.wikipedia.org/wiki/Zagreb\">Zagreb</a>"
    );
    // The box dump has the format of the Chromium reference.
    let boxes = client.call("dom.boxes", Value::Null).unwrap();
    let reference: Value = serde_json::from_str(
        &std::fs::read_to_string(repo_root().join("fixtures/pages/senko-net/reference/boxes.json"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        boxes["elements"].as_array().unwrap().len(),
        reference["elements"].as_array().unwrap().len()
    );
    stop(client, thread);
}

#[test]
fn hover_underlines_links() {
    let (mut client, thread) = senko_net();
    let link = client.query_selector("main a").unwrap().unwrap();
    let before = client.screenshot(false).unwrap();
    let (x, y) = center(&mut client, link);
    client.mouse_move(x, y).unwrap();
    let info = client.info().unwrap();
    assert_eq!(info["hoveredLink"], "https://en.wikipedia.org/wiki/Zagreb");
    assert_eq!(info["cursor"], "pointer");
    let hovered = client.screenshot(false).unwrap();
    assert_ne!(before, hovered);
    let image = swb_paint::decode(&hovered).unwrap();
    let pixmap = image.raster().unwrap();
    assert_eq!((pixmap.width(), pixmap.height()), (1280, 800));
    // Over plain text, the text cursor.
    let paragraph = client.query_selector("p").unwrap().unwrap();
    let [x, y, ..] = rect(&mut client, paragraph);
    client.mouse_move(x as f32 + 5.0, y as f32 + 10.0).unwrap();
    assert_eq!(client.info().unwrap()["cursor"], "text");
    stop(client, thread);
}

#[test]
fn links_navigate_and_history_goes_back() {
    let (mut client, thread) = senko_net();
    let link = client.query_selector("main a").unwrap().unwrap();
    client.click_node(link).unwrap();
    // The target is not in the fixture: the page shows an error.
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let info = client.info().unwrap();
    assert_eq!(info["url"], "https://en.wikipedia.org/wiki/Zagreb");
    assert_eq!(info["loadState"], "failed");
    assert_eq!(info["canGoBack"], true);
    let back = client.call("page.back", Value::Null).unwrap();
    assert_eq!(back["navigated"], true);
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(client.info().unwrap()["url"], "https://senko.net/");
    stop(client, thread);
}

#[test]
fn keyboard_focus_and_selection() {
    let (mut client, thread) = senko_net();
    assert!(client.key("Tab", &[]).unwrap());
    let focused = client.info().unwrap()["focusedNode"].as_u64();
    assert_eq!(focused, client.query_selector("main a").unwrap());
    assert!(client.key("a", &["Control"]).unwrap());
    let selection = client.call("selection.get", Value::Null).unwrap();
    let text = selection["text"].as_str().unwrap();
    assert!(
        text.starts_with("Senko's corner of the Web\n\nHey there!\n\nI'm Senko Rašić."),
        "{text}"
    );
    assert!(text.ends_with("~ est. 2000 ~"), "{text}");
    client.call("selection.clear", Value::Null).unwrap();
    let selection = client.call("selection.get", Value::Null).unwrap();
    assert_eq!(selection["text"], "");
    // A double click selects a word: "there" in "Hey there!", about 45 px
    // from the start of the line.
    let first = client.query_selector("p").unwrap().unwrap();
    let [x, y, ..] = rect(&mut client, first);
    let (x, y) = (x + 45.0, y + 10.0);
    client
        .call("input.click", json!({ "x": x, "y": y, "clickCount": 2 }))
        .unwrap();
    let selection = client.call("selection.get", Value::Null).unwrap();
    assert_eq!(selection["text"], "there");
    stop(client, thread);
}

#[test]
fn scrolling_and_viewport() {
    let (mut client, thread) = senko_net();
    client
        .call("page.setViewport", json!({ "width": 400, "height": 300 }))
        .unwrap();
    let result = client
        .call("page.scrollBy", json!({ "dx": 0, "dy": 100 }))
        .unwrap();
    assert_eq!(result["scroll"]["y"], 100.0);
    let info = client.info().unwrap();
    assert_eq!(info["viewport"]["width"], 400.0);
    // The narrow layout (max-width: 480px media query) is taller than the
    // wide one (879 px).
    assert!(info["contentSize"]["height"].as_f64().unwrap() > 1400.0);
    let full = client.screenshot(true).unwrap();
    let image = swb_paint::decode(&full).unwrap();
    let pixmap = image.raster().unwrap();
    assert_eq!(pixmap.width(), 400);
    assert!(pixmap.height() > 1400);
    stop(client, thread);
}

#[test]
fn a_click_on_a_box_taller_than_its_scrollport_hits_its_visible_part() {
    // The label is partly visible; scroll into view puts its top at the
    // top of the scrollport, and its center stays hidden below.
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    client
        .navigate(
            "data:text/html,<body style='margin:0'><input type=checkbox id=c>\
             <div id=s style='overflow:auto;height:100px;width:200px'>\
             <div style='height:60px'></div>\
             <label for=c id=l style='display:block;height:300px'>label</label>\
             <div style='height:300px'></div></div><div style='height:2000px'></div>",
        )
        .unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let label = client.query_selector("#l").unwrap().unwrap();
    client.click_node(label).unwrap();
    let checkbox = client.query_selector("#c").unwrap().unwrap();
    let value = client
        .call("dom.value", json!({ "nodeId": checkbox }))
        .unwrap();
    assert_eq!(value["checked"], true);
    stop(client, thread);
}

#[test]
fn scrolling_elements() {
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    client
        .navigate(
            "data:text/html,<body style='margin:0'><div id=s style='overflow:auto;height:100px;\
             width:200px'><div style='height:300px'></div><input type=checkbox id=c></div>\
             <div style='height:2000px'></div>",
        )
        .unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let s = client.query_selector("#s").unwrap().unwrap();
    let info = client
        .call("dom.scrollInfo", json!({ "nodeId": s }))
        .unwrap();
    assert_eq!(info["scroll"], json!({ "x": 0.0, "y": 0.0 }));
    assert_eq!(info["clientHeight"], 100.0);
    assert_eq!(info["scrollable"], true);
    let max = info["scrollHeight"].as_f64().unwrap() - 100.0;
    assert!(max > 200.0, "{info}");
    // The wheel over the container scrolls it, not the page.
    let wheel = client
        .call(
            "input.wheel",
            json!({ "x": 50, "y": 50, "dx": 0, "dy": 60 }),
        )
        .unwrap();
    assert_eq!(wheel["scrolled"], true);
    let info = client
        .call("dom.scrollInfo", json!({ "nodeId": s }))
        .unwrap();
    assert_eq!(info["scroll"]["y"], 60.0);
    assert_eq!(client.info().unwrap()["scroll"]["y"], 0.0);
    let scrolled = client
        .call("dom.scrollTo", json!({ "nodeId": s, "x": 0, "y": 1e6 }))
        .unwrap();
    assert_eq!(scrolled["scroll"]["y"].as_f64(), Some(max));
    client
        .call("dom.scrollTo", json!({ "nodeId": s, "x": 0, "y": 0 }))
        .unwrap();
    // A click on a node that the container hides scrolls it into view.
    let checkbox = client.query_selector("#c").unwrap().unwrap();
    client.click_node(checkbox).unwrap();
    let value = client
        .call("dom.value", json!({ "nodeId": checkbox }))
        .unwrap();
    assert_eq!(value["checked"], true);
    let info = client
        .call("dom.scrollInfo", json!({ "nodeId": s }))
        .unwrap();
    assert!(info["scroll"]["y"].as_f64().unwrap() > 0.0, "{info}");
    assert_eq!(
        rpc_code(client.call("dom.scrollTo", json!({ "nodeId": s }))),
        RpcError::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(client.call("dom.scrollInfo", json!({ "nodeId": 999_999 }))),
        RpcError::FAILED
    );
    stop(client, thread);
}

#[test]
fn errors() {
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    assert_eq!(
        rpc_code(client.call("no.such", Value::Null)),
        RpcError::METHOD_NOT_FOUND
    );
    assert_eq!(
        rpc_code(client.call("page.navigate", json!({ "url": 5 }))),
        RpcError::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(client.call("page.navigate", json!({ "url": "not a url" }))),
        RpcError::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(client.call("dom.querySelectorAll", json!({ "selector": "p" }))),
        RpcError::FAILED
    );
    assert_eq!(
        rpc_code(client.call("input.key", json!({ "key": "NoSuchKey" }))),
        RpcError::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(client.call("page.setViewport", json!({ "width": 0, "height": 10 }))),
        RpcError::INVALID_PARAMS
    );
    client.navigate("data:text/html,<p id=p>x</p>").unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(
        rpc_code(client.call("dom.text", json!({ "nodeId": 999_999 }))),
        RpcError::FAILED
    );
    assert_eq!(
        rpc_code(client.call("dom.querySelectorAll", json!({ "selector": "p[" }))),
        RpcError::INVALID_PARAMS
    );
    assert_eq!(
        rpc_code(client.call("input.click", json!({ "x": 1 }))),
        RpcError::INVALID_PARAMS
    );
    stop(client, thread);
}

#[test]
fn wait_for_load_times_out() {
    // The fetcher does not answer within the test.
    let (mut client, thread) = start(Arc::new(Slow(Duration::from_secs(5))));
    client.navigate("https://slow.test/").unwrap();
    assert!(!client.wait_for_load(Duration::from_millis(100)).unwrap());
    assert_eq!(client.info().unwrap()["loadState"], "loadingDocument");
    stop(client, thread);
}

#[test]
fn malformed_messages_and_web_pages_are_rejected() {
    let (thread, port) = spawn(Arc::new(NetworkFetcher::new()));
    let client = Client::connect(port).unwrap();
    {
        // A second connection on the same server.
        let (mut raw, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}/")).unwrap();
        raw.send(tungstenite::Message::text("{not json")).unwrap();
        let reply: Value = serde_json::from_str(raw.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply["error"]["code"], RpcError::PARSE_ERROR);
        raw.send(tungstenite::Message::text("{\"id\": 1}")).unwrap();
        let reply: Value = serde_json::from_str(raw.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply["error"]["code"], RpcError::INVALID_REQUEST);
    }
    // Browsers send an Origin header: a web page cannot connect.
    let mut request = tungstenite::client::IntoClientRequest::into_client_request(format!(
        "ws://127.0.0.1:{port}/"
    ))
    .unwrap();
    request
        .headers_mut()
        .insert("Origin", "https://evil.test".parse().unwrap());
    assert!(tungstenite::connect(request).is_err());
    stop(client, thread);
}

#[test]
fn a_waiting_request_does_not_block_other_connections() {
    // The fetcher answers (with an error) after 3 s.
    let (thread, port) = spawn(Arc::new(Slow(Duration::from_secs(3))));
    let mut waiting = Client::connect(port).unwrap();
    waiting.navigate("https://slow.test/").unwrap();
    let waiter = thread::spawn(move || {
        let loaded = waiting.wait_for_load(TIMEOUT).unwrap();
        (waiting, loaded)
    });
    thread::sleep(Duration::from_millis(100));
    let mut other = Client::connect(port).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(other.info().unwrap()["loadState"], "loadingDocument");
    assert!(started.elapsed() < Duration::from_secs(1));
    let (waiting, loaded) = waiter.join().unwrap();
    assert!(loaded);
    drop(waiting);
    stop(other, thread);
}

#[test]
fn large_requests_close_the_connection() {
    use std::io::Write;
    let (thread, port) = spawn(Arc::new(NetworkFetcher::new()));
    let stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let (mut raw, _) = tungstenite::client(format!("ws://127.0.0.1:{port}/"), stream).unwrap();
    // The header of a masked text frame of 2 MB; the server closes the
    // connection with the close code 1009 ("message too big") after it.
    let mut header = vec![0x81, 0xff];
    header.extend_from_slice(&2_000_000_u64.to_be_bytes());
    header.extend_from_slice(&[1, 2, 3, 4]);
    raw.get_mut().write_all(&header).unwrap();
    match raw.read() {
        Ok(tungstenite::Message::Close(Some(frame))) => {
            assert_eq!(
                frame.code,
                tungstenite::protocol::frame::coding::CloseCode::Size
            );
        }
        other => panic!("expected a close frame, got {other:?}"),
    }
    // The server still serves other clients.
    let client = Client::connect(port).unwrap();
    stop(client, thread);
}

#[test]
fn connections_are_limited() {
    let (thread, port) = spawn(Arc::new(NetworkFetcher::new()));
    let url = format!("ws://127.0.0.1:{port}/");
    let mut open: Vec<_> = (0..16)
        .map(|_| tungstenite::connect(url.as_str()).unwrap())
        .collect();
    assert!(tungstenite::connect(url.as_str()).is_err());
    // After one connection closes, a new one works.
    open.pop();
    let client = (0..50)
        .find_map(|_| {
            thread::sleep(Duration::from_millis(20));
            Client::connect(port).ok()
        })
        .expect("a connection after one closed");
    drop(open);
    stop(client, thread);
}

#[test]
fn the_server_stops_with_the_browser() {
    let (thread, port) = spawn(Arc::new(NetworkFetcher::new()));
    stop(Client::connect(port).unwrap(), thread);
    let refused = (0..50).any(|_| {
        thread::sleep(Duration::from_millis(20));
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
    });
    assert!(refused, "the port still accepts connections");
}

#[test]
fn drag_selection_over_the_protocol() {
    let (mut client, thread) = senko_net();
    let first = client.query_selector("p").unwrap().unwrap();
    let [x, y, ..] = rect(&mut client, first);
    let y = y + 10.0;
    client
        .call("input.mouseDown", json!({ "x": x + 1.0, "y": y }))
        .unwrap();
    client
        .call("input.mouseMove", json!({ "x": x + 300.0, "y": y }))
        .unwrap();
    client
        .call("input.mouseUp", json!({ "x": x + 300.0, "y": y }))
        .unwrap();
    let selection = client.call("selection.get", Value::Null).unwrap();
    assert_eq!(selection["text"], "Hey there!");
    let changed = client.call("selection.selectAll", Value::Null).unwrap();
    assert_eq!(changed["changed"], true);
    stop(client, thread);
}

#[test]
fn cookies_get_and_clear() {
    let fetcher = Arc::new(NetworkFetcher::new());
    let request = swb_net::Request::get(
        swb_net::Url::parse("https://example.com/").unwrap(),
        swb_net::Destination::Document,
    );
    let headers: swb_net::Headers = [("Set-Cookie", "sid=abc; Secure; HttpOnly; Max-Age=60")]
        .into_iter()
        .collect();
    let jar = fetcher.cookie_jar().unwrap();
    jar.store_response_cookies(&request, &headers);
    let (mut client, thread) = start(fetcher);

    let result = client.call("cookies.get", Value::Null).unwrap();
    let cookies = result["cookies"].as_array().unwrap();
    assert_eq!(cookies.len(), 1);
    let cookie = &cookies[0];
    assert_eq!(cookie["name"], "sid");
    assert_eq!(cookie["value"], "abc");
    assert_eq!(cookie["domain"], "example.com");
    assert_eq!(cookie["hostOnly"], true);
    assert_eq!(cookie["path"], "/");
    assert_eq!(cookie["secure"], true);
    assert_eq!(cookie["httpOnly"], true);
    assert_eq!(cookie["sameSite"], "Default");
    assert!(cookie["expires"].is_i64());

    assert_eq!(
        client.call("cookies.clear", Value::Null).unwrap(),
        json!({})
    );
    assert_eq!(
        client.call("cookies.get", Value::Null).unwrap(),
        json!({ "cookies": [] })
    );
    stop(client, thread);
}

#[test]
fn typing_into_a_form_and_submitting_it() {
    let dir = std::env::temp_dir().join(format!("swb-automation-forms-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("form.html"),
        "<!DOCTYPE html><form action=result.html><input id=q name=q>\
         <input id=c type=checkbox name=c><textarea id=t></textarea></form><input id=r>",
    )
    .unwrap();
    std::fs::write(dir.join("result.html"), "<title>result</title>").unwrap();
    let url = swb_net::Url::from_file_path(dir.join("form.html")).unwrap();
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    client.navigate(url.as_str()).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    // Nothing editable has the focus yet.
    assert_eq!(
        rpc_code(client.call("input.type", json!({ "text": "x" }))),
        RpcError::FAILED
    );
    let q = client.query_selector("#q").unwrap().unwrap();
    let c = client.query_selector("#c").unwrap().unwrap();
    let t = client.query_selector("#t").unwrap().unwrap();
    client.click_node(t).unwrap();
    client.type_text("one\ntwo").unwrap();
    assert_eq!(client.value(t).unwrap().as_deref(), Some("one\ntwo"));
    // A tab presses Tab: typing goes on in the next field.
    client.type_text("\tthree").unwrap();
    assert_eq!(client.value(t).unwrap().as_deref(), Some("one\ntwo"));
    let r = client.query_selector("#r").unwrap().unwrap();
    assert_eq!(client.value(r).unwrap().as_deref(), Some("three"));
    client.click_node(c).unwrap();
    let checkbox = client.call("dom.value", json!({ "nodeId": c })).unwrap();
    assert_eq!(checkbox["checked"], true);
    assert_eq!(checkbox["value"], "on");
    let form = client.query_selector("form").unwrap().unwrap();
    assert_eq!(client.value(form).unwrap(), None);
    client.click_node(q).unwrap();
    client.type_text("hello world").unwrap();
    assert_eq!(client.value(q).unwrap().as_deref(), Some("hello world"));
    // A line break presses Enter: the form is submitted.
    client.type_text("\n").unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let info = client.info().unwrap();
    assert_eq!(info["title"], "result");
    let url = info["url"].as_str().unwrap();
    assert!(url.ends_with("result.html?q=hello+world&c=on"), "{url}");
    stop(client, thread);
    let _ = std::fs::remove_dir_all(&dir);
}

/// (`%23` is `#`, which would start the fragment of the URL.)
const SCRIPTING_PAGE: &str = "data:text/html,<!DOCTYPE html><style>%23m{width:10px;height:10px}\
    @media (scripting){%23m{width:20px}}</style><div id=m></div><noscript id=n><p id=p>x</p></noscript>";

/// The width of `#m`, which is 20 if scripting is enabled for the document.
fn media_width(client: &mut Client) -> f64 {
    let m = client.query_selector("#m").unwrap().unwrap();
    rect(client, m)[2]
}

#[test]
fn the_javascript_setting_applies_to_the_next_document() {
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    // Off by default.
    let info = client.info().unwrap();
    assert_eq!(info["javascript"], false);
    assert_eq!(info["documentJavascript"], false);
    client.navigate(SCRIPTING_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(media_width(&mut client), 10.0);
    assert!(client.query_selector("#p").unwrap().is_some());

    // The change shows in `page.info` at once, but not in the document.
    assert_eq!(
        client
            .call("page.setJavaScript", json!({ "enabled": true }))
            .unwrap(),
        json!({})
    );
    let info = client.info().unwrap();
    assert_eq!(info["javascript"], true);
    assert_eq!(info["documentJavascript"], false);
    assert_eq!(media_width(&mut client), 10.0);

    // A reload applies it: the noscript content is text now.
    client.call("page.reload", Value::Null).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let info = client.info().unwrap();
    assert_eq!(info["javascript"], true);
    assert_eq!(info["documentJavascript"], true);
    assert_eq!(media_width(&mut client), 20.0);
    assert!(client.query_selector("#p").unwrap().is_none());
    let n = client.query_selector("#n").unwrap().unwrap();
    let html = client
        .call("dom.outerHtml", json!({ "nodeId": n }))
        .unwrap();
    assert_eq!(html["html"], "<noscript id=\"n\"><p id=p>x</p></noscript>");

    // A navigation applies it as well; turn it off again.
    client
        .call("page.setJavaScript", json!({ "enabled": false }))
        .unwrap();
    assert_eq!(client.info().unwrap()["documentJavascript"], true);
    client.navigate(SCRIPTING_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let info = client.info().unwrap();
    assert_eq!(info["javascript"], false);
    assert_eq!(info["documentJavascript"], false);
    assert_eq!(media_width(&mut client), 10.0);
    stop(client, thread);
}

/// `page.info.flushes` counts the style and layout runs of the document;
/// `focus()` after a DOM change computes the style of one element (the
/// focusability check); its scroll into view waits until a script reads
/// the geometry or the task ends, so it forces no run here (feature 7b).
#[test]
fn page_info_counts_the_flushes() {
    let (thread, port) = spawn_with(Arc::new(NetworkFetcher::new()), true);
    let mut client = Client::connect(port).unwrap();
    client
        .navigate(
            "data:text/html,<!DOCTYPE html><div id=m>x</div><script>\
             const i = document.createElement('input'); document.body.append(i); i.focus();\
             </script>",
        )
        .unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let m = client.query_selector("#m").unwrap().unwrap();
    rect(&mut client, m);
    let flushes = &client.info().unwrap()["flushes"];
    assert!(flushes["style"].as_u64().unwrap() >= 1, "{flushes}");
    assert!(flushes["layout"].as_u64().unwrap() >= 1, "{flushes}");
    assert!(flushes["layoutMs"].as_f64().is_some(), "{flushes}");
    assert_eq!(flushes["elementStyle"], 1, "{flushes}");
    assert_eq!(flushes["forcedStyle"], 0, "{flushes}");
    assert_eq!(flushes["forcedLayout"], 0, "{flushes}");
    stop(client, thread);
}

#[test]
fn the_javascript_option_of_the_session() {
    let (thread, port) = spawn_with(Arc::new(NetworkFetcher::new()), true);
    let mut client = Client::connect(port).unwrap();
    assert_eq!(client.info().unwrap()["javascript"], true);
    client.navigate(SCRIPTING_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(client.info().unwrap()["documentJavascript"], true);
    assert_eq!(media_width(&mut client), 20.0);
    stop(client, thread);
}

#[test]
fn set_javascript_checks_its_parameters() {
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    for params in [json!({}), json!({ "enabled": "yes" }), Value::Null] {
        assert_eq!(
            rpc_code(client.call("page.setJavaScript", params)),
            RpcError::INVALID_PARAMS
        );
    }
    assert_eq!(client.info().unwrap()["javascript"], false);
    stop(client, thread);
}

/// A page whose inline script logs and changes the title.
const SCRIPT_PAGE: &str = "data:text/html,<!DOCTYPE html><title>A</title><p id=p>x</p>\
    <script>console.log('hello', 1); console.error('bad'); document.title = 'B';</script>";

#[test]
fn evaluate_and_console_messages() {
    let (thread, port) = spawn_with(Arc::new(NetworkFetcher::new()), true);
    let mut client = Client::connect(port).unwrap();
    client.navigate(SCRIPT_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(client.info().unwrap()["title"], "B");
    let evaluate = |client: &mut Client, expression: &str| {
        client
            .call("page.evaluate", json!({ "expression": expression }))
            .unwrap()
    };
    assert_eq!(
        evaluate(&mut client, "[document.title, p.nodeName, 1 / 0, -0]"),
        json!({ "value": ["B", "P", null, 0] })
    );
    assert_eq!(
        evaluate(&mut client, "null.x"),
        json!({ "error": "TypeError: Cannot read properties of null (reading 'x')" })
    );
    assert_eq!(
        evaluate(&mut client, "Promise.resolve({ a: [1] })"),
        json!({ "value": { "a": [1] } })
    );
    assert_eq!(
        evaluate(&mut client, "'\\ud800'"),
        json!({ "value": "\u{fffd}" })
    );
    assert_eq!(
        client.call("page.consoleMessages", Value::Null).unwrap(),
        json!({ "messages": [
            { "level": "log", "text": "hello 1", "frameId": 0 },
            { "level": "error", "text": "bad", "frameId": 0 },
        ] })
    );
    assert_eq!(
        rpc_code(client.call("page.evaluate", json!({}))),
        RpcError::INVALID_PARAMS
    );
    stop(client, thread);
}

#[test]
fn evaluate_without_javascript_is_an_error() {
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    client.navigate(SCRIPT_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    assert_eq!(client.info().unwrap()["title"], "A");
    assert_eq!(
        rpc_code(client.call("page.evaluate", json!({ "expression": "1" }))),
        RpcError::FAILED
    );
    assert_eq!(
        client.call("page.consoleMessages", Value::Null).unwrap(),
        json!({ "messages": [] })
    );
    stop(client, thread);
}

/// A page whose timers change the title: after 50 ms and every 10 ms
/// until the count reaches 5.
const TIMER_PAGE: &str = "data:text/html,<!DOCTYPE html><title>0</title><script>\
    let n = 0; setTimeout(() => { const id = setInterval(() => { document.title = String(++n); if (n === 5) clearInterval(id); }, 10); }, 50);\
    </script>";

#[test]
fn timers_run_in_the_server_loop_and_wait_for_idle_and_promises() {
    let (thread, port) = spawn_with(Arc::new(NetworkFetcher::new()), true);
    let mut client = Client::connect(port).unwrap();
    client.navigate(TIMER_PAGE).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    // The timers run in real time while the server waits.
    let idle = json!({ "quietMs": 100, "timeoutMs": 5000 });
    assert_eq!(
        client.call("page.waitForIdle", idle).unwrap(),
        json!({ "idle": true })
    );
    assert_eq!(client.info().unwrap()["title"], "5");
    // A promise that a timer settles: the answer waits for it.
    let later = "new Promise((r) => setTimeout(() => r(document.title + '!'), 30))";
    assert_eq!(
        client
            .call("page.evaluate", json!({ "expression": later }))
            .unwrap(),
        json!({ "value": "5!" })
    );
    let never = json!({ "expression": "new Promise(() => {})", "timeoutMs": 50 });
    assert_eq!(
        client.call("page.evaluate", never).unwrap(),
        json!({ "error": "Error: the promise did not settle in time" })
    );
    // An interval keeps the page busy.
    let interval = json!({ "expression": "setInterval(() => {}, 5)" });
    client.call("page.evaluate", interval).unwrap();
    let busy = json!({ "quietMs": 50, "timeoutMs": 200 });
    assert_eq!(
        client.call("page.waitForIdle", busy).unwrap(),
        json!({ "idle": false })
    );
    stop(client, thread);
}

/// A page with a frame `f` (named `inner`) that has a frame `deep`, and a
/// hidden frame; opened in a headless browser.
///
/// Each test has a folder of its own (`name`): the tests run side by side, and a write empties
/// a file that another test could load at that moment.
fn frames_site(name: &str) -> (Client, JoinHandle<()>) {
    let dir = std::env::temp_dir().join(format!(
        "swb-automation-frames-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("parent.html"),
        "<!DOCTYPE html><style>body{margin:0}iframe{position:absolute;left:100px;top:50px;\
         width:300px;height:150px;border:0}</style><iframe id=f name=inner src=f.html></iframe>\
         <iframe id=hidden src=g.html style='display:none'></iframe>",
    )
    .unwrap();
    std::fs::write(
        dir.join("f.html"),
        "<!DOCTYPE html><style>body{margin:0}</style><p id=p style='margin:0;height:20px'>in the frame</p>\
         <input id=c type=checkbox style='position:absolute;left:10px;top:60px'>\
         <iframe id=deep src=g.html style='position:absolute;left:0;top:90px;width:100px;height:50px;border:0'></iframe>",
    )
    .unwrap();
    std::fs::write(dir.join("g.html"), "<!DOCTYPE html><p id=q>deep</p>").unwrap();
    let url = swb_net::Url::from_file_path(dir.join("parent.html")).unwrap();
    let (mut client, thread) = start(Arc::new(NetworkFetcher::new()));
    client.navigate(url.as_str()).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    (client, thread)
}

/// `page.frames` (ADR 0031 section 10).
#[test]
fn page_frames_lists_the_frame_tree() {
    let (mut client, thread) = frames_site("tree");
    let frames = client.call("page.frames", Value::Null).unwrap()["frames"].clone();
    let frames = frames.as_array().unwrap();
    assert_eq!(frames.len(), 4);
    let top = &frames[0];
    assert_eq!(top["parentId"], Value::Null);
    assert_eq!(top["nodeId"], Value::Null);
    assert!(top["url"].as_str().unwrap().ends_with("/parent.html"));
    let (inner, deep, hidden) = (&frames[1], &frames[2], &frames[3]);
    assert_eq!(inner["parentId"], top["frameId"]);
    assert_eq!(inner["name"], "inner");
    assert!(inner["url"].as_str().unwrap().ends_with("/f.html"));
    assert!(inner["origin"].is_string());
    assert_eq!(inner["box"], json!([100.0, 50.0, 300.0, 150.0]));
    let container = client.query_selector("#f").unwrap().unwrap();
    assert_eq!(inner["nodeId"], json!(container));
    assert_eq!(deep["parentId"], inner["frameId"]);
    assert_eq!(deep["box"], json!([0.0, 90.0, 100.0, 50.0]));
    assert_eq!(hidden["box"], Value::Null);
    assert_eq!(client.info().unwrap()["frames"], 3);
    stop(client, thread);
}

/// `page.evaluate` and `page.consoleMessages` with a `frameId` and scripts in
/// the frame (M9 feature 12b1). A frame of another origin evaluates in a runtime
/// of its own (feature 13b); the console has the messages of all runtimes.
#[test]
fn evaluate_and_console_take_a_frame_id() {
    let dir = std::env::temp_dir().join(format!(
        "swb-automation-frame-scripts-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("parent.html"),
        "<!DOCTYPE html><script>console.log('from the top')</script>\
         <iframe id=s srcdoc=\"<script>console.log('from s'); window.v = 41</script>\"></iframe>\
         <iframe id=x src=other.html></iframe>",
    )
    .unwrap();
    std::fs::write(dir.join("other.html"), "<!DOCTYPE html><p>other").unwrap();
    let url = swb_net::Url::from_file_path(dir.join("parent.html")).unwrap();
    let (thread, port) = spawn_with(Arc::new(NetworkFetcher::new()), true);
    let mut client = Client::connect(port).unwrap();
    client.navigate(url.as_str()).unwrap();
    assert!(client.wait_for_load(TIMEOUT).unwrap());
    let frames = client.call("page.frames", Value::Null).unwrap()["frames"].clone();
    let (s, x) = (frames[1]["frameId"].clone(), frames[2]["frameId"].clone());
    let value = client
        .call(
            "page.evaluate",
            json!({ "expression": "[window.v + 1, location.href]", "frameId": s }),
        )
        .unwrap();
    assert_eq!(value, json!({ "value": [42, "about:srcdoc"] }));
    let console = client
        .call("page.consoleMessages", json!({ "frameId": s }))
        .unwrap();
    assert_eq!(console["messages"][0]["text"], "from s");
    assert_eq!(console["messages"].as_array().unwrap().len(), 1);
    assert_eq!(console["messages"][0]["frameId"], s);
    let all = client.call("page.consoleMessages", Value::Null).unwrap();
    assert_eq!(all["messages"].as_array().unwrap().len(), 2);
    let evaluate = json!({ "expression": "console.log('from x'); typeof parent.document === 'undefined'", "frameId": x });
    let answer = client.call("page.evaluate", evaluate).unwrap();
    assert!(
        answer["error"]
            .as_str()
            .unwrap()
            .starts_with("SecurityError"),
        "{answer}"
    );
    let console = client
        .call("page.consoleMessages", json!({ "frameId": x }))
        .unwrap();
    assert_eq!(console["messages"][0]["text"], "from x");
    assert_eq!(console["messages"][0]["frameId"], x);
    stop(client, thread);
}

/// `frameId` for `dom.*`, the input that takes a node, `page.evaluate` and
/// `page.consoleMessages`.
#[test]
fn methods_take_a_frame_id() {
    let (mut client, thread) = frames_site("ids");
    let frames = client.call("page.frames", Value::Null).unwrap()["frames"].clone();
    let (f, deep) = (frames[1]["frameId"].clone(), frames[2]["frameId"].clone());
    let in_frame = |client: &mut Client, selector: &str, frame: &Value| {
        client
            .call(
                "dom.querySelector",
                json!({ "selector": selector, "frameId": frame }),
            )
            .unwrap()["nodeId"]
            .clone()
    };

    // The `dom.*` methods take the frame; node IDs and boxes are its own.
    let p = in_frame(&mut client, "#p", &f);
    assert!(p.is_u64());
    let text = client
        .call("dom.text", json!({ "nodeId": p, "frameId": f }))
        .unwrap();
    assert_eq!(text["text"], "in the frame");
    assert_eq!(in_frame(&mut client, "#p", &Value::Null), Value::Null);
    let boxes = client.call("dom.boxes", json!({ "frameId": f })).unwrap();
    assert!(boxes["url"].as_str().unwrap().ends_with("/f.html"));

    // A click on a node or a point of the frame reaches it through the page.
    let c = in_frame(&mut client, "#c", &f);
    let checked = |client: &mut Client| {
        let params = json!({ "nodeId": c, "frameId": f });
        client.call("dom.value", params).unwrap()["checked"].clone()
    };
    let click = json!({ "nodeId": c, "frameId": f });
    client.call("input.click", click).unwrap();
    assert_eq!(checked(&mut client), true);
    let click = json!({ "x": 15.0, "y": 65.0, "frameId": f });
    client.call("input.click", click).unwrap();
    assert_eq!(checked(&mut client), false);
    // A node of the nested frame.
    let q = in_frame(&mut client, "#q", &deep);
    let text = client
        .call("dom.text", json!({ "nodeId": q, "frameId": deep }))
        .unwrap();
    assert_eq!(text["text"], "deep");

    // JavaScript is off here, so an evaluation fails and the console is
    // empty; the other methods take no frame; an invented or malformed ID is
    // an error.
    let evaluate = json!({ "expression": "1", "frameId": f });
    let code = rpc_code(client.call("page.evaluate", evaluate));
    assert_eq!(code, RpcError::FAILED);
    let console = client
        .call("page.consoleMessages", json!({ "frameId": f }))
        .unwrap();
    assert_eq!(console, json!({ "messages": [] }));
    let scroll = json!({ "x": 0, "y": 0, "frameId": f });
    let code = rpc_code(client.call("page.scrollTo", scroll));
    assert_eq!(code, RpcError::INVALID_PARAMS);
    let invented = json!({ "selector": "p", "frameId": 987_654u64 });
    let code = rpc_code(client.call("dom.querySelector", invented));
    assert_eq!(code, RpcError::FAILED);
    let malformed = json!({ "nodeId": 1, "frameId": "x" });
    let code = rpc_code(client.call("dom.text", malformed));
    assert_eq!(code, RpcError::INVALID_PARAMS);
    stop(client, thread);
}
