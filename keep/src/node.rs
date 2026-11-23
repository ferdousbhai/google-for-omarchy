//! Keep's nodes, as the phone app's protocol sends them, read and changed
//! as raw JSON.
//!
//! Everything in Keep is a node. A note is a `NOTE` node under `root` whose
//! text is in one `LIST_ITEM` child; a checklist is a `LIST` node with one
//! `LIST_ITEM` child per line, an indented line naming the item it is under
//! in `superListItemId`; an image, drawing or recording is a `BLOB` child.
//! Items are ordered by `sortValue`, highest first.
//!
//! A node is never rebuilt from what this code understands of it. The JSON
//! Keep sent is kept whole ([`Nodes`]) and an edit patches the few fields it
//! is about (`text`, `checked`, `title`, the timestamps), so the colour,
//! labels, pin, reminders, collaborators and attachments of a note go back
//! exactly as they came. `BLOB` nodes are never sent at all.
//!
//! The reference is gkeepapi 0.17.1 (`node.py`); what differs from it is
//! said where it does.

use std::collections::BTreeMap;

use icloud_session::time::rfc3339_millis;
use serde_json::{Value, json};

use crate::markdown::{self, Content, Item, Kind};

/// Every node of the account, by `id`, as Keep last sent it.
pub type Nodes = BTreeMap<String, Value>;

/// The id of the node every note is under.
pub const ROOT: &str = "root";
/// How far apart new items' sort values are, so one fits between two later.
const SORT_STEP: i64 = 10_000;

/// A note as the folder sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub archived: bool,
    pub pinned: bool,
    /// In Keep's trash, or deleted for good.
    pub trashed: bool,
    pub content: Content,
    /// How many images, drawings and recordings it holds. They stay in Keep.
    pub attachments: usize,
}

/// Where new ids and sort values come from: seeded by the clock and the
/// process's hash seed in a run, by a constant in the tests.
#[derive(Debug, Clone)]
pub struct Ids(u64);

impl Ids {
    pub fn new() -> Ids {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(icloud_session::time::now_ms());
        h.write_u32(std::process::id());
        Ids(h.finish() | 1)
    }

    pub fn seeded(seed: u64) -> Ids {
        Ids(seed | 1)
    }

    fn next(&mut self) -> u64 {
        // xorshift64*: ids only have to be unlikely to collide.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A node id as the app makes one: the time in hex, a dot, sixteen hex digits.
    pub fn node(&mut self, now_ms: i64) -> String {
        format!("{:x}.{:016x}", now_ms.max(0), self.next())
    }

    /// The `clientSessionId` of a run.
    pub fn session(&mut self, now_ms: i64) -> String {
        format!("s--{}--{}", now_ms, 1_000_000_000 + self.next() % 9_000_000_000)
    }

    /// A sort value for a node with no neighbours to go between.
    fn sort(&mut self) -> i64 {
        (1_000_000_000 + self.next() % 9_000_000_000) as i64
    }
}

impl Default for Ids {
    fn default() -> Self {
        Ids::new()
    }
}

/// A time as Keep writes one. gkeepapi sends microseconds; Keep itself
/// answers in milliseconds, which is what this sends.
pub fn stamp(ms: i64) -> String {
    rfc3339_millis(ms)
}

/// Whether a timestamp says something happened: Keep writes the epoch for
/// "not trashed" and "not deleted".
fn is_set(node: &Value, which: &str) -> bool {
    node["timestamps"][which]
        .as_str()
        .is_some_and(|s| !s.starts_with("1970-01-01T00:00:00"))
}

fn str_of<'a>(node: &'a Value, key: &str) -> &'a str {
    node[key].as_str().unwrap_or("")
}

/// `sortValue` comes as a string (an int64 in JSON); gkeepapi sends numbers.
fn sort_of(node: &Value) -> i64 {
    match &node["sortValue"] {
        Value::String(s) => s.parse().unwrap_or(0),
        v => v.as_i64().unwrap_or(0),
    }
}

/// The item a list item is under, if any. Keep writes "" or leaves it out.
fn super_of(node: &Value) -> Option<&str> {
    node["superListItemId"].as_str().filter(|s| !s.is_empty())
}

/// Takes the `nodes` of one answer into `nodes`. A node that comes without
/// a `parentId` is gone for good (gkeepapi's reading of it), and so is
/// dropped; anything else replaces what was there.
pub fn apply(nodes: &mut Nodes, changed: Vec<Value>) {
    for node in changed {
        let Some(id) = node["id"].as_str().map(str::to_string) else {
            continue;
        };
        if node.get("parentId").is_some_and(|p| !p.is_null()) {
            nodes.insert(id, node);
        } else {
            nodes.remove(&id);
        }
    }
}

/// The live `LIST_ITEM` children of each parent, in display order (highest
/// sort value first), and the number of `BLOB` children.
struct Children<'a> {
    items: BTreeMap<&'a str, Vec<&'a Value>>,
    blobs: BTreeMap<&'a str, usize>,
}

fn children(nodes: &Nodes) -> Children<'_> {
    let mut items: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    let mut blobs: BTreeMap<&str, usize> = BTreeMap::new();
    for node in nodes.values() {
        if is_set(node, "deleted") {
            continue;
        }
        let parent = str_of(node, "parentId");
        match str_of(node, "type") {
            "LIST_ITEM" => items.entry(parent).or_default().push(node),
            "BLOB" => *blobs.entry(parent).or_default() += 1,
            _ => {}
        }
    }
    for list in items.values_mut() {
        list.sort_by(|a, b| sort_of(b).cmp(&sort_of(a)).then(str_of(a, "id").cmp(str_of(b, "id"))));
    }
    Children { items, blobs }
}

/// A checklist's items in the order its file lists them: each top-level
/// item, then the items under it. One under an item that is gone, or under
/// one that is itself indented, is shown at the top level.
fn list_order<'a>(items: &[&'a Value]) -> Vec<(&'a Value, bool)> {
    let top = |n: &Value| match super_of(n) {
        None => true,
        Some(sup) => !items.iter().any(|p| str_of(p, "id") == sup && super_of(p).is_none()),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter().filter(|n| top(n)) {
        out.push((*item, false));
        let id = str_of(item, "id");
        out.extend(
            items
                .iter()
                .filter(|n| super_of(n) == Some(id) && !top(n))
                .map(|n| (*n, true)),
        );
    }
    out
}

fn item_of(node: &Value, indented: bool) -> Item {
    Item {
        text: markdown::item_text(str_of(node, "text")),
        checked: node["checked"].as_bool().unwrap_or(false),
        indented,
    }
}

fn note_of(node: &Value, kids: &Children<'_>) -> Option<Note> {
    let id = str_of(node, "id");
    let none = Vec::new();
    let items = kids.items.get(id).unwrap_or(&none);
    let content = match str_of(node, "type") {
        // More than one text item is not a shape the app makes; shown
        // joined, and [`edit`] refuses to change it.
        "NOTE" if items.is_empty() => Content::Text(markdown::text(str_of(node, "text"))),
        "NOTE" => Content::Text(
            items
                .iter()
                .map(|n| markdown::text(str_of(n, "text")))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "LIST" => Content::List(list_order(items).into_iter().map(|(n, ind)| item_of(n, ind)).collect()),
        _ => return None,
    };
    Some(Note {
        id: id.to_string(),
        title: str_of(node, "title").to_string(),
        archived: node["isArchived"].as_bool().unwrap_or(false),
        pinned: node["isPinned"].as_bool().unwrap_or(false),
        trashed: is_set(node, "trashed") || is_set(node, "deleted"),
        content,
        attachments: kids.blobs.get(id).copied().unwrap_or(0),
    })
}

/// Every note and checklist of the account, trashed ones included.
pub fn notes(nodes: &Nodes) -> Vec<Note> {
    let kids = children(nodes);
    nodes
        .values()
        .filter(|n| str_of(n, "parentId") == ROOT)
        .filter_map(|n| note_of(n, &kids))
        .collect()
}

/// One note, if the account has it.
pub fn note(nodes: &Nodes, id: &str) -> Option<Note> {
    let node = nodes.get(id).filter(|n| str_of(n, "parentId") == ROOT)?;
    note_of(node, &children(nodes))
}

fn timestamps(now: &str) -> Value {
    json!({"kind": "notes#timestamps", "created": now, "updated": now, "userEdited": now})
}

/// What gkeepapi gives a node it makes.
fn defaults() -> (Value, Value) {
    (
        json!({
            "newListItemPlacement": "BOTTOM",
            "graveyardState": "COLLAPSED",
            "checkedListItemsPolicy": "GRAVEYARD",
        }),
        json!({"kind": "notes#annotationsGroup"}),
    )
}

/// The node's `updated` time, and `userEdited` too: what the app sets on a
/// node whose text, tick or title a person changed.
fn touch(node: &mut Value, now: &str) {
    if !node["timestamps"].is_object() {
        node["timestamps"] = json!({"kind": "notes#timestamps"});
    }
    node["timestamps"]["updated"] = json!(now);
    node["timestamps"]["userEdited"] = json!(now);
}

fn new_item(
    id: &str,
    parent: &str,
    parent_server_id: &Value,
    sup: Option<&str>,
    item: &Item,
    sort: i64,
    now: &str,
) -> Value {
    let (settings, annotations) = defaults();
    json!({
        "id": id,
        "kind": "notes#node",
        "type": "LIST_ITEM",
        "parentId": parent,
        "sortValue": sort.to_string(),
        "text": item.text,
        "timestamps": timestamps(now),
        "nodeSettings": settings,
        "annotationsGroup": annotations,
        "parentServerId": parent_server_id,
        "superListItemId": sup,
        "checked": item.checked,
    })
}

/// The nodes of a note that is not in Keep yet, the note first: what the
/// app sends for one just written. `id` is the note's.
pub fn create(ids: &mut Ids, now_ms: i64, id: &str, title: &str, archived: bool, content: &Content) -> Vec<Value> {
    let now = stamp(now_ms);
    let (settings, annotations) = defaults();
    let mut out = vec![json!({
        "id": id,
        "kind": "notes#node",
        "type": match content.kind() { Kind::Note => "NOTE", Kind::List => "LIST" },
        "parentId": ROOT,
        "sortValue": ids.sort().to_string(),
        "text": "",
        "timestamps": timestamps(&now),
        "nodeSettings": settings,
        "annotationsGroup": annotations,
        "color": "DEFAULT",
        "isArchived": archived,
        "isPinned": false,
        "title": title,
        "collaborators": [],
    })];
    match content {
        Content::Text(text) => {
            let item = Item {
                text: text.clone(),
                checked: false,
                indented: false,
            };
            out.push(new_item(
                &ids.node(now_ms),
                id,
                &Value::Null,
                None,
                &item,
                ids.sort(),
                &now,
            ));
        }
        Content::List(items) => {
            let top = ids.sort().max(SORT_STEP * (items.len() as i64 + 1));
            let mut above: Option<String> = None;
            for (n, item) in items.iter().enumerate() {
                let item_id = ids.node(now_ms);
                let sup = if item.indented { above.clone() } else { None };
                out.push(new_item(
                    &item_id,
                    id,
                    &Value::Null,
                    sup.as_deref(),
                    item,
                    top - SORT_STEP * n as i64,
                    &now,
                ));
                if !item.indented {
                    above = Some(item_id);
                }
            }
        }
    }
    out
}

/// What gkeepapi sends as a note's `collaborators`: the people in
/// `roleInfo`. Sent beside the raw node so that the request holds
/// everything gkeepapi's would.
fn collaborators(node: &Value) -> Value {
    let people = node["roleInfo"].as_array().map(Vec::as_slice).unwrap_or_default();
    Value::Array(
        people
            .iter()
            .filter(|p| p["email"].is_string())
            .map(|p| json!({"email": p["email"], "role": p["role"], "auxiliary_type": "None"}))
            .collect(),
    )
}

/// What an edit made in a file asks of a note.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Edit {
    pub title: Option<String>,
    pub archived: Option<bool>,
    pub content: Option<Content>,
}

/// The nodes to send for `edit`: the note, and each item of it that
/// changed, was added or was removed. Each is the JSON Keep sent with only
/// the changed fields patched. `Err` says why the note cannot be edited
/// from a file.
pub fn edit(nodes: &Nodes, id: &str, edit: &Edit, ids: &mut Ids, now_ms: i64) -> Result<Vec<Value>, String> {
    let now = stamp(now_ms);
    let mut parent = nodes
        .get(id)
        .cloned()
        .ok_or_else(|| "the note is no longer in Keep".to_string())?;
    let kids = children(nodes);
    let none = Vec::new();
    let items = kids.items.get(id).unwrap_or(&none);
    let mut out = Vec::new();

    match (&edit.content, str_of(&parent, "type")) {
        (None, _) => {}
        (Some(Content::Text(text)), "NOTE") => match items.as_slice() {
            [] => {
                let item = Item {
                    text: text.clone(),
                    checked: false,
                    indented: false,
                };
                out.push(new_item(
                    &ids.node(now_ms),
                    id,
                    &parent["serverId"],
                    None,
                    &item,
                    ids.sort(),
                    &now,
                ));
            }
            [only] => {
                if markdown::text(str_of(only, "text")) != *text {
                    let mut node = (*only).clone();
                    node["text"] = json!(text);
                    touch(&mut node, &now);
                    out.push(node);
                }
            }
            _ => return Err("its text is in several parts in Keep; edit it in Keep".to_string()),
        },
        (Some(Content::List(wanted)), "LIST") => {
            out.extend(edit_list(id, &parent["serverId"], items, wanted, ids, now_ms)?);
        }
        _ => return Err("the note changed between text and checklist in Keep".to_string()),
    }

    if let Some(title) = &edit.title {
        parent["title"] = json!(title);
    }
    if let Some(archived) = edit.archived {
        parent["isArchived"] = json!(archived);
    }
    if out.is_empty() && edit.title.is_none() && edit.archived.is_none() {
        return Ok(out);
    }
    touch(&mut parent, &now);
    parent["collaborators"] = collaborators(&parent);
    out.insert(0, parent);
    Ok(out)
}

/// The item nodes to send so that the checklist reads as `wanted`.
fn edit_list(
    parent: &str,
    parent_server_id: &Value,
    items: &[&Value],
    wanted: &[Item],
    ids: &mut Ids,
    now_ms: i64,
) -> Result<Vec<Value>, String> {
    let now = stamp(now_ms);
    let current = list_order(items);
    let shown: Vec<Item> = current.iter().map(|(n, ind)| item_of(n, *ind)).collect();
    let pairs = markdown::pair(&shown, wanted);

    // Each wanted line's node id (new ones made here), and the id it is under.
    let mut line_ids: Vec<String> = Vec::with_capacity(wanted.len());
    let mut supers: Vec<Option<String>> = Vec::with_capacity(wanted.len());
    let mut above: Option<String> = None;
    for (item, pair) in wanted.iter().zip(&pairs) {
        let id = match pair {
            Some(b) => str_of(current[*b].0, "id").to_string(),
            None => ids.node(now_ms),
        };
        supers.push(if item.indented { above.clone() } else { None });
        if !item.indented {
            above = Some(id.clone());
        }
        line_ids.push(id);
    }

    // Sort values: an item keeps its own while the kept items are still in
    // order, and a new line goes between its neighbours. A reordered file,
    // or neighbours with no room between them, renumbers the whole list.
    let mut sorts: Vec<Option<i64>> = pairs.iter().map(|p| p.map(|b| sort_of(current[b].0))).collect();
    let kept: Vec<i64> = sorts.iter().flatten().copied().collect();
    let mut fits = kept.windows(2).all(|w| w[0] > w[1]);
    let mut at = 0;
    while fits && at < sorts.len() {
        if sorts[at].is_some() {
            at += 1;
            continue;
        }
        let end = (at..sorts.len()).find(|&n| sorts[n].is_some()).unwrap_or(sorts.len());
        let run = (end - at) as i64;
        let upper = at.checked_sub(1).and_then(|n| sorts[n]);
        let lower = sorts.get(end).copied().flatten();
        let (first, step) = match (upper, lower) {
            (None, None) => (ids.sort().max(SORT_STEP * (run + 1)), SORT_STEP),
            (None, Some(lower)) => (lower + SORT_STEP * run, SORT_STEP),
            (Some(upper), None) => (upper - SORT_STEP, SORT_STEP),
            (Some(upper), Some(lower)) => {
                let step = (upper - lower) / (run + 1);
                (upper - step, step)
            }
        };
        if step < 1 || first - step * (run - 1) < 1 {
            fits = false;
            break;
        }
        for n in 0..run {
            sorts[at + n as usize] = Some(first - step * n);
        }
        at = end;
    }
    if !fits {
        let top = kept
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .max(SORT_STEP * (wanted.len() as i64 + 1));
        for (n, sort) in sorts.iter_mut().enumerate() {
            *sort = Some(top - SORT_STEP * n as i64);
        }
    }

    let mut out = Vec::new();
    for (n, item) in wanted.iter().enumerate() {
        let sort = sorts[n].expect("every line was given a sort value");
        let sup = supers[n].as_deref();
        let Some(b) = pairs[n] else {
            out.push(new_item(&line_ids[n], parent, parent_server_id, sup, item, sort, &now));
            continue;
        };
        let (old, was_indented) = current[b];
        let mut node = old.clone();
        let mut changed = false;
        if shown[b].text != item.text {
            node["text"] = json!(item.text);
            changed = true;
        }
        if shown[b].checked != item.checked {
            node["checked"] = json!(item.checked);
            changed = true;
        }
        // Left alone while the line is where it was: an item Keep holds
        // under one that is gone is not rewritten for being shown outdented.
        if was_indented != item.indented || (item.indented && super_of(old) != sup) {
            node["superListItemId"] = json!(sup);
            changed = true;
        }
        if sort_of(old) != sort {
            node["sortValue"] = json!(sort.to_string());
            changed = true;
        }
        if changed {
            touch(&mut node, &now);
            out.push(node);
        }
    }
    // A removed line deletes its item, as the app does: an item has no trash.
    for (b, (old, _)) in current.iter().enumerate() {
        if !pairs.contains(&Some(b)) {
            let mut node = (*old).clone();
            touch(&mut node, &now);
            node["timestamps"]["deleted"] = json!(now);
            out.push(node);
        }
    }
    Ok(out)
}

/// The note, moved to Keep's trash: only its `trashed` time is set, as the
/// app does. Keep empties its trash after seven days.
pub fn trash(nodes: &Nodes, id: &str, now_ms: i64) -> Option<Value> {
    let mut node = nodes.get(id)?.clone();
    if !node["timestamps"].is_object() {
        node["timestamps"] = json!({"kind": "notes#timestamps"});
    }
    node["timestamps"]["trashed"] = json!(stamp(now_ms));
    node["collaborators"] = collaborators(&node);
    Some(node)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;

    /// A made-up text note as Keep sends one, with fields this code does
    /// not know.
    pub(crate) fn text_note(id: &str, title: &str, text: &str) -> Vec<Value> {
        vec![
            json!({
                "id": id, "kind": "notes#node", "type": "NOTE", "parentId": "root",
                "serverId": format!("srv-{id}"), "baseVersion": "3", "sortValue": "5000000",
                "title": title, "text": "", "color": "TEAL", "isArchived": false, "isPinned": true,
                "labelIds": [{"labelId": "label.1", "deleted": "1970-01-01T00:00:00.000Z"}],
                "roleInfo": [{"email": "owner@example.com", "role": "O", "type": "NRT"}],
                "reminders": [{"kind": "made-up"}],
                "timestamps": {"kind": "notes#timestamps", "created": "2026-01-01T10:00:00.000Z",
                    "updated": "2026-01-02T10:00:00.000Z", "trashed": "1970-01-01T00:00:00.000Z",
                    "userEdited": "2026-01-02T10:00:00.000Z"},
                "nodeSettings": {"newListItemPlacement": "TOP", "graveyardState": "EXPANDED",
                    "checkedListItemsPolicy": "DEFAULT"},
                "annotationsGroup": {"kind": "notes#annotationsGroup"},
                "someFutureField": {"keep": "me"},
            }),
            json!({
                "id": format!("{id}.text"), "kind": "notes#node", "type": "LIST_ITEM", "parentId": id,
                "serverId": format!("srv-{id}-text"), "baseVersion": "2", "sortValue": "1000",
                "text": text, "checked": false, "parentServerId": format!("srv-{id}"),
                "timestamps": {"kind": "notes#timestamps", "created": "2026-01-01T10:00:00.000Z",
                    "updated": "2026-01-02T10:00:00.000Z"},
                "nodeSettings": {"newListItemPlacement": "TOP", "graveyardState": "EXPANDED",
                    "checkedListItemsPolicy": "DEFAULT"},
                "annotationsGroup": {"kind": "notes#annotationsGroup"},
            }),
        ]
    }

    /// A made-up checklist: `(text, checked, the item it is under)`.
    pub(crate) fn list_note(id: &str, title: &str, items: &[(&str, bool, Option<usize>)]) -> Vec<Value> {
        let mut out = text_note(id, title, "");
        out.truncate(1);
        out[0]["type"] = json!("LIST");
        for (n, (text, checked, under)) in items.iter().enumerate() {
            out.push(json!({
                "id": format!("{id}.{n}"), "kind": "notes#node", "type": "LIST_ITEM", "parentId": id,
                "serverId": format!("srv-{id}-{n}"), "baseVersion": "1",
                "sortValue": (900_000 - 100_000 * n as i64).to_string(),
                "text": text, "checked": checked,
                "superListItemId": under.map(|u| format!("{id}.{u}")),
                "timestamps": {"kind": "notes#timestamps", "created": "2026-01-01T10:00:00.000Z",
                    "updated": "2026-01-02T10:00:00.000Z"},
                "nodeSettings": {"newListItemPlacement": "TOP", "graveyardState": "EXPANDED",
                    "checkedListItemsPolicy": "DEFAULT"},
                "annotationsGroup": {"kind": "notes#annotationsGroup"},
                "itemFutureField": 7,
            }));
        }
        out
    }

    pub(crate) fn nodes_of(lists: Vec<Vec<Value>>) -> Nodes {
        let mut nodes = Nodes::new();
        apply(&mut nodes, lists.into_iter().flatten().collect());
        nodes
    }

    fn item(text: &str, checked: bool, indented: bool) -> Item {
        Item {
            text: text.into(),
            checked,
            indented,
        }
    }

    /// `nodes` after Keep takes `sent`, as far as content goes.
    fn after(nodes: &Nodes, sent: Vec<Value>) -> Nodes {
        let mut nodes = nodes.clone();
        apply(&mut nodes, sent);
        nodes
    }

    #[test]
    fn a_text_note_reads_from_its_one_item() {
        let nodes = nodes_of(vec![text_note("n1", "Plan", "first\r\nsecond")]);
        let note = note(&nodes, "n1").unwrap();
        assert_eq!(note.title, "Plan");
        assert_eq!(note.content, Content::Text("first\nsecond".into()));
        assert!(note.pinned && !note.archived && !note.trashed);
        assert_eq!(notes(&nodes).len(), 1);
    }

    #[test]
    fn a_checklist_reads_in_sort_order_with_nesting() {
        let nodes = nodes_of(vec![list_note(
            "l1",
            "Shop",
            &[("Bread", true, None), ("Dark", false, Some(0)), ("Milk", false, None)],
        )]);
        assert_eq!(
            note(&nodes, "l1").unwrap().content,
            Content::List(vec![
                item("Bread", true, false),
                item("Dark", false, true),
                item("Milk", false, false)
            ])
        );
    }

    #[test]
    fn a_deleted_item_and_a_node_without_a_parent_are_gone() {
        let mut nodes = nodes_of(vec![list_note("l1", "Shop", &[("A", false, None), ("B", false, None)])]);
        let mut gone = nodes["l1.0"].clone();
        gone["timestamps"]["deleted"] = json!("2026-02-01T00:00:00.000Z");
        apply(&mut nodes, vec![gone]);
        assert_eq!(
            note(&nodes, "l1").unwrap().content,
            Content::List(vec![item("B", false, false)])
        );
        apply(&mut nodes, vec![json!({"id": "l1.1", "kind": "notes#node"})]);
        assert_eq!(note(&nodes, "l1").unwrap().content, Content::List(vec![]));
    }

    #[test]
    fn trashed_and_attachments_are_seen() {
        let mut lists = text_note("n1", "Pic", "caption");
        lists[0]["timestamps"]["trashed"] = json!("2026-03-01T00:00:00.000Z");
        lists.push(
            json!({"id": "n1.blob", "kind": "notes#node", "type": "BLOB", "parentId": "n1",
            "blob": {"type": "IMAGE"}, "timestamps": {}}),
        );
        let nodes = nodes_of(vec![lists]);
        let note = note(&nodes, "n1").unwrap();
        assert!(note.trashed);
        assert_eq!(note.attachments, 1);
    }

    #[test]
    fn a_text_edit_patches_the_item_and_keeps_every_other_field() {
        let mut lists = text_note("n1", "Plan", "old");
        lists.push(
            json!({"id": "n1.blob", "kind": "notes#node", "type": "BLOB", "parentId": "n1",
            "blob": {"type": "IMAGE"}, "timestamps": {}}),
        );
        let nodes = nodes_of(vec![lists]);
        let change = Edit {
            content: Some(Content::Text("new text".into())),
            ..Edit::default()
        };
        let sent = edit(&nodes, "n1", &change, &mut Ids::seeded(1), NOW).unwrap();
        assert_eq!(sent.len(), 2, "the note and its text item; never the attachment");
        let (parent, child) = (&sent[0], &sent[1]);
        assert_eq!(child["id"], "n1.text");
        assert_eq!(child["text"], "new text");
        assert_eq!(child["baseVersion"], "2");
        assert_eq!(child["timestamps"]["updated"], stamp(NOW));
        assert_eq!(child["timestamps"]["created"], "2026-01-01T10:00:00.000Z");

        // Only the times and gkeepapi's `collaborators` differ from what Keep sent.
        let mut expected = nodes["n1"].clone();
        expected["timestamps"]["updated"] = json!(stamp(NOW));
        expected["timestamps"]["userEdited"] = json!(stamp(NOW));
        expected["collaborators"] = json!([{"email": "owner@example.com", "role": "O", "auxiliary_type": "None"}]);
        assert_eq!(parent, &expected);
        for kept in [
            "color",
            "isPinned",
            "labelIds",
            "roleInfo",
            "reminders",
            "someFutureField",
            "serverId",
        ] {
            assert_eq!(parent[kept], nodes["n1"][kept], "{kept}");
        }
        assert_eq!(
            note(&after(&nodes, sent), "n1").unwrap().content,
            Content::Text("new text".into())
        );
    }

    #[test]
    fn an_edit_that_changes_nothing_sends_nothing() {
        let nodes = nodes_of(vec![
            text_note("n1", "Plan", "same\r\ntext"),
            list_note("l1", "Shop", &[("A\nB", false, None), ("C", true, None)]),
        ]);
        for id in ["n1", "l1"] {
            let change = Edit {
                content: Some(note(&nodes, id).unwrap().content),
                ..Edit::default()
            };
            assert_eq!(
                edit(&nodes, id, &change, &mut Ids::seeded(1), NOW).unwrap(),
                Vec::<Value>::new()
            );
        }
    }

    #[test]
    fn a_title_and_archive_change_send_only_the_note() {
        let nodes = nodes_of(vec![text_note("n1", "Plan", "text")]);
        let change = Edit {
            title: Some("Plan B".into()),
            archived: Some(true),
            content: None,
        };
        let sent = edit(&nodes, "n1", &change, &mut Ids::seeded(1), NOW).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["title"], "Plan B");
        assert_eq!(sent[0]["isArchived"], true);
        assert_eq!(sent[0]["color"], "TEAL");
    }

    #[test]
    fn a_checklist_edit_ticks_rewords_adds_and_removes() {
        let nodes = nodes_of(vec![list_note(
            "l1",
            "Shop",
            &[("Milk", false, None), ("Bread", false, None), ("Eggs", false, None)],
        )]);
        let wanted = vec![
            item("Oat milk", false, false),
            item("Butter", false, false),
            item("Eggs", true, false),
        ];
        let change = Edit {
            content: Some(Content::List(wanted.clone())),
            ..Edit::default()
        };
        let sent = edit(&nodes, "l1", &change, &mut Ids::seeded(1), NOW).unwrap();
        let by_id = |id: &str| sent.iter().find(|n| n["id"] == id).unwrap();
        assert_eq!(by_id("l1.0")["text"], "Oat milk");
        assert_eq!(by_id("l1.0")["itemFutureField"], 7);
        assert_eq!(by_id("l1.0")["sortValue"], "900000", "a kept item keeps its place");
        assert_eq!(by_id("l1.2")["checked"], true);
        assert_eq!(by_id("l1.1")["timestamps"]["deleted"], stamp(NOW));
        let added: Vec<&Value> = sent.iter().filter(|n| n["text"] == "Butter").collect();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["parentId"], "l1");
        assert_eq!(added[0]["parentServerId"], "srv-l1");
        assert!(added[0].get("serverId").is_none() && added[0].get("baseVersion").is_none());
        let sort: i64 = added[0]["sortValue"].as_str().unwrap().parse().unwrap();
        assert!(sort < 900_000 && sort > 700_000, "between its neighbours: {sort}");
        assert_eq!(sent[0]["id"], "l1");
        assert_eq!(note(&after(&nodes, sent), "l1").unwrap().content, Content::List(wanted));
    }

    #[test]
    fn a_checklist_edit_keeps_nesting_and_reorders() {
        let nodes = nodes_of(vec![list_note(
            "l1",
            "Shop",
            &[("A", false, None), ("B", false, Some(0)), ("C", false, None)],
        )]);
        // C first, B outdented, a new line under C.
        let wanted = vec![
            item("C", false, false),
            item("Under C", false, true),
            item("A", false, false),
            item("B", false, false),
        ];
        let change = Edit {
            content: Some(Content::List(wanted.clone())),
            ..Edit::default()
        };
        let sent = edit(&nodes, "l1", &change, &mut Ids::seeded(1), NOW).unwrap();
        let under = sent.iter().find(|n| n["text"] == "Under C").unwrap();
        assert_eq!(under["superListItemId"], "l1.2");
        assert_eq!(
            sent.iter().find(|n| n["id"] == "l1.1").unwrap()["superListItemId"],
            Value::Null
        );
        assert_eq!(note(&after(&nodes, sent), "l1").unwrap().content, Content::List(wanted));
    }

    #[test]
    fn lines_added_at_either_end_and_with_no_room_between() {
        let mut lists = list_note("l1", "Shop", &[("A", false, None), ("B", false, None)]);
        lists[1]["sortValue"] = json!("11");
        lists[2]["sortValue"] = json!("10");
        let nodes = nodes_of(vec![lists]);
        for wanted in [
            vec!["First", "A", "B"],
            vec!["A", "B", "Last"],
            vec!["A", "Squeezed", "B"],
        ] {
            let wanted: Vec<Item> = wanted.into_iter().map(|t| item(t, false, false)).collect();
            let change = Edit {
                content: Some(Content::List(wanted.clone())),
                ..Edit::default()
            };
            let sent = edit(&nodes, "l1", &change, &mut Ids::seeded(1), NOW).unwrap();
            assert_eq!(note(&after(&nodes, sent), "l1").unwrap().content, Content::List(wanted));
        }
    }

    #[test]
    fn a_new_note_is_what_the_app_sends_for_one() {
        let mut ids = Ids::seeded(7);
        let id = ids.node(NOW);
        assert!(id.starts_with(&format!("{NOW:x}.")) && id.len() == format!("{NOW:x}").len() + 17);
        let sent = create(&mut ids, NOW, &id, "Fresh", true, &Content::Text("body".into()));
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["type"], "NOTE");
        assert_eq!(sent[0]["parentId"], "root");
        assert_eq!(sent[0]["isArchived"], true);
        assert_eq!(sent[0]["timestamps"]["created"], "2027-01-15T08:00:00.000Z");
        assert_eq!(sent[1]["type"], "LIST_ITEM");
        assert_eq!(sent[1]["parentId"], id.as_str());
        let nodes = nodes_of(vec![sent]);
        let made = note(&nodes, &id).unwrap();
        assert_eq!((made.title.as_str(), made.archived), ("Fresh", true));
        assert_eq!(made.content, Content::Text("body".into()));

        let list = Content::List(vec![
            item("A", false, false),
            item("B", true, true),
            item("C", false, false),
        ]);
        let id = ids.node(NOW);
        let nodes = nodes_of(vec![create(&mut ids, NOW, &id, "List", false, &list)]);
        assert_eq!(nodes[&id]["type"], "LIST");
        assert_eq!(note(&nodes, &id).unwrap().content, list);
    }

    #[test]
    fn trashing_sets_only_the_trashed_time() {
        let nodes = nodes_of(vec![text_note("n1", "Plan", "text")]);
        let sent = trash(&nodes, "n1", NOW).unwrap();
        let mut expected = nodes["n1"].clone();
        expected["timestamps"]["trashed"] = json!(stamp(NOW));
        expected["collaborators"] = json!([{"email": "owner@example.com", "role": "O", "auxiliary_type": "None"}]);
        assert_eq!(sent, expected);
        assert!(note(&after(&nodes, vec![sent]), "n1").unwrap().trashed);
    }

    #[test]
    fn a_note_of_an_unusual_shape_is_not_edited() {
        let mut lists = text_note("n1", "Plan", "one");
        let mut second = lists[1].clone();
        second["id"] = json!("n1.text2");
        second["text"] = json!("two");
        second["sortValue"] = json!("900");
        lists.push(second);
        let nodes = nodes_of(vec![lists]);
        assert_eq!(note(&nodes, "n1").unwrap().content, Content::Text("one\ntwo".into()));
        let change = Edit {
            content: Some(Content::Text("x".into())),
            ..Edit::default()
        };
        assert!(edit(&nodes, "n1", &change, &mut Ids::seeded(1), NOW).is_err());
    }
}
