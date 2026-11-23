//! A stand-in for Google in the tests: the sign-in endpoint that hands out
//! access tokens, and Keep's `changes` call over a set of made-up notes.
//!
//! It keeps what gkeepapi shows of the real one: every node has a version
//! counter, an answer holds the nodes changed since `targetVersion` (the
//! client's own included), an answer can be cut short (`truncated`) and
//! continued from its `toVersion`, a node the client sends replaces the
//! stored one whole (so a field the client dropped is lost here too, and a
//! test sees it), new nodes get a `serverId`, and a node deleted for good
//! comes back without a `parentId`.
//!
//! Nothing here is from a real account.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

#[derive(Default)]
struct Inner {
    /// Each node with the version at which it last changed.
    nodes: Vec<(u64, Value)>,
    version: u64,
    /// Every `changes` request body, in order.
    requests: Vec<Value>,
    /// At most this many nodes per answer, when not 0.
    page: usize,
    /// The number of the access token that is valid now.
    token: u64,
    serial: u64,
}

pub struct Fake {
    pub url: String,
    inner: Arc<Mutex<Inner>>,
    server: Arc<tiny_http::Server>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn is_set(node: &Value, which: &str) -> bool {
    node["timestamps"][which]
        .as_str()
        .is_some_and(|s| !s.starts_with("1970-01-01T00:00:00"))
}

impl Inner {
    fn put(&mut self, mut node: Value) {
        self.version += 1;
        let id = node["id"].as_str().expect("a node has an id").to_string();
        let old = self.nodes.iter().position(|(_, n)| n["id"] == id.as_str());
        let base: u64 = old
            .and_then(|at| self.nodes[at].1["baseVersion"].as_str()?.parse().ok())
            .unwrap_or(0);
        if is_set(&node, "deleted") {
            node = json!({"id": id, "kind": "notes#node", "type": node["type"]});
        } else {
            if node.get("serverId").is_none_or(Value::is_null) {
                self.serial += 1;
                node["serverId"] = json!(format!("srv-{}", self.serial));
            }
            node["baseVersion"] = json!((base + 1).to_string());
        }
        match old {
            Some(at) => self.nodes[at] = (self.version, node),
            None => self.nodes.push((self.version, node)),
        }
    }

    fn changes(&mut self, body: Value) -> Value {
        let target: Option<u64> = body["targetVersion"].as_str().map(|v| v.parse().expect("a version"));
        for node in body["nodes"].as_array().cloned().unwrap_or_default() {
            self.put(node);
        }
        self.requests.push(body);
        let mut changed: Vec<&(u64, Value)> = self
            .nodes
            .iter()
            .filter(|(at, node)| match target {
                Some(target) => *at > target,
                // A first sync has no use for what is already gone.
                None => node.get("parentId").is_some(),
            })
            .collect();
        changed.sort_by_key(|(at, _)| *at);
        let truncated = self.page > 0 && changed.len() > self.page;
        if truncated {
            changed.truncate(self.page);
        }
        let to = if truncated {
            changed.last().map_or(self.version, |(at, _)| *at)
        } else {
            self.version
        };
        json!({
            "kind": "notes#downSync",
            "toVersion": to.to_string(),
            "truncated": truncated,
            "nodes": changed.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>(),
        })
    }
}

fn respond(request: tiny_http::Request, status: u16, body: String) {
    let _ = request.respond(tiny_http::Response::from_string(body).with_status_code(status));
}

impl Fake {
    pub fn start() -> Fake {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("a local port"));
        let url = format!("http://{}", server.server_addr().to_ip().expect("an IP address"));
        let inner = Arc::new(Mutex::new(Inner::default()));
        let (srv, state) = (server.clone(), inner.clone());
        let thread = std::thread::spawn(move || {
            for mut request in srv.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let mut inner = state.lock().unwrap();
                match request.url() {
                    "/auth" => {
                        inner.token += 1;
                        let expiry = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap()
                            .as_secs()
                            + 3600;
                        let answer = format!("Auth=fake-token-{}\nExpiry={expiry}\n", inner.token);
                        respond(request, 200, answer);
                    }
                    "/notes/v1/changes" => {
                        let wanted = format!("OAuth fake-token-{}", inner.token);
                        let authorized = request
                            .headers()
                            .iter()
                            .any(|h| h.field.equiv("Authorization") && h.value.as_str() == wanted);
                        if !authorized {
                            let answer = json!({"error": {"code": 401, "message": "Invalid Credentials"}});
                            respond(request, 401, answer.to_string());
                            continue;
                        }
                        let answer = inner.changes(serde_json::from_str(&body).expect("a JSON request"));
                        respond(request, 200, answer.to_string());
                    }
                    _ => respond(request, 404, String::new()),
                }
            }
        });
        Fake {
            url,
            inner,
            server,
            thread: Some(thread),
        }
    }

    /// Puts nodes in the account, as another device would.
    pub fn add(&self, nodes: Vec<Value>) {
        let mut inner = self.inner.lock().unwrap();
        for node in nodes {
            inner.put(node);
        }
    }

    /// Changes one node, as another device would.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut inner = self.inner.lock().unwrap();
        let mut node = inner
            .nodes
            .iter()
            .find(|(_, n)| n["id"] == id)
            .unwrap_or_else(|| panic!("no node {id}"))
            .1
            .clone();
        change(&mut node);
        inner.put(node);
    }

    pub fn node(&self, id: &str) -> Option<Value> {
        let inner = self.inner.lock().unwrap();
        inner.nodes.iter().find(|(_, n)| n["id"] == id).map(|(_, n)| n.clone())
    }

    /// Every node that is not deleted for good.
    pub fn nodes(&self) -> Vec<Value> {
        let inner = self.inner.lock().unwrap();
        inner
            .nodes
            .iter()
            .filter(|(_, n)| n.get("parentId").is_some())
            .map(|(_, n)| n.clone())
            .collect()
    }

    /// The live notes and checklists titled `title`.
    pub fn titled(&self, title: &str) -> Vec<Value> {
        self.nodes()
            .into_iter()
            .filter(|n| n["parentId"] == "root" && n["title"] == title)
            .collect()
    }

    /// The live items of a note, highest sort value first.
    pub fn items(&self, parent: &str) -> Vec<Value> {
        let mut items: Vec<Value> = self
            .nodes()
            .into_iter()
            .filter(|n| n["parentId"] == parent && n["type"] == "LIST_ITEM")
            .collect();
        items.sort_by_key(|n| std::cmp::Reverse(n["sortValue"].as_str().map_or(0, |s| s.parse::<i64>().unwrap())));
        items
    }

    pub fn requests(&self) -> Vec<Value> {
        self.inner.lock().unwrap().requests.clone()
    }

    /// How many nodes clients have sent, over every request.
    pub fn sent(&self) -> usize {
        self.requests()
            .iter()
            .map(|r| r["nodes"].as_array().map_or(0, Vec::len))
            .sum()
    }

    pub fn set_page(&self, page: usize) {
        self.inner.lock().unwrap().page = page;
    }

    /// Ends the access token handed out last, as Google does early at times.
    pub fn expire_token(&self) {
        self.inner.lock().unwrap().token += 1;
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn common(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "notes#node",
        "timestamps": {
            "kind": "notes#timestamps",
            "created": "2026-01-01T10:00:00.000Z",
            "updated": "2026-01-02T10:00:00.000Z",
            "trashed": "1970-01-01T00:00:00.000Z",
            "userEdited": "2026-01-02T10:00:00.000Z",
        },
        "nodeSettings": {
            "newListItemPlacement": "TOP",
            "graveyardState": "EXPANDED",
            "checkedListItemsPolicy": "DEFAULT",
        },
        "annotationsGroup": {"kind": "notes#annotationsGroup"},
    })
}

fn merged(mut node: Value, more: Value) -> Value {
    for (key, value) in more.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

fn top(id: &str, kind: &str, title: &str) -> Value {
    merged(
        common(id),
        json!({
            "type": kind, "parentId": "root", "sortValue": "5000000", "title": title, "text": "",
            "color": "TEAL", "isArchived": false, "isPinned": true,
            "labelIds": [{"labelId": "label.made-up", "deleted": "1970-01-01T00:00:00.000Z"}],
            "roleInfo": [{"email": "owner@example.com", "role": "O", "type": "NRT"}],
            "reminders": [{"description": "made up"}],
            // Fields Keep sends that gkeepapi does not know, and one made up.
            "baseNoteRevision": "4", "moved": "2026-01-01T10:00:00.000Z", "representation": "NOTE",
            "lastModifierEmail": "owner@example.com", "xplatModel": true,
            "someFutureField": {"keep": "me"},
        }),
    )
}

/// A text note with a colour, a pin, a label, a reminder and a field no
/// client knows: `id` and `<id>.text`.
pub fn text_note(id: &str, title: &str, text: &str) -> Vec<Value> {
    vec![
        top(id, "NOTE", title),
        merged(
            common(&format!("{id}.text")),
            // As Keep sends a note's text item: no sort value, no tick.
            json!({"type": "LIST_ITEM", "parentId": id, "parentServerId": format!("srv-{id}"), "text": text}),
        ),
    ]
}

/// A checklist: `(text, ticked, the index of the item it is under)`, as
/// `<id>.0`, `<id>.1`, …
pub fn list_note(id: &str, title: &str, items: &[(&str, bool, Option<usize>)]) -> Vec<Value> {
    let mut out = vec![top(id, "LIST", title)];
    for (n, (text, checked, under)) in items.iter().enumerate() {
        out.push(merged(
            common(&format!("{id}.{n}")),
            json!({
                "type": "LIST_ITEM", "parentId": id,
                "sortValue": (900_000 - 100_000 * n as i64).to_string(),
                "text": text, "checked": checked,
                "superListItemId": under.map(|u| format!("{id}.{u}")),
                "itemFutureField": 7,
            }),
        ));
    }
    out
}

/// An image attached to `parent`: never sent by a client that leaves
/// attachments alone.
pub fn image(parent: &str) -> Value {
    merged(
        common(&format!("{parent}.image")),
        json!({
            "type": "BLOB", "parentId": parent, "sortValue": "1",
            "blob": {"kind": "notes#blob", "type": "IMAGE", "mimetype": "image/png", "width": 2, "height": 2},
        }),
    )
}
