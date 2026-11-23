//! A note's text as a Markdown file, and back.
//!
//! A text note's file is the note's text and nothing else: the title is the
//! file's name, so nothing in the file has to be told apart from the text. A
//! checklist's file is one checkbox line per item, an item under another
//! indented by four spaces (Keep nests one level deep):
//!
//! ```text
//! - [ ] Oat milk
//! - [x] Rye bread
//!     - [ ] The dark one
//! ```
//!
//! A line carries no ID. Which item of the note a line is, is worked out by
//! [`pair`] when an edited file is sent: the same text is the same item, then
//! the closest remaining texts pair up (an item reworded), and what is left
//! over was added or removed. The rule is `folder.rs`'s in icloud-reminders.
//!
//! What a file shows is a normal form of the note ([`text`], [`item_text`]):
//! `\r\n` is written `\n`, and a line break inside a checklist item is
//! written as a space. A note is only ever compared in this form, so a note
//! that holds either is not sent back changed because its file cannot show
//! it; the item or text is rewritten in Keep only when its line is edited.

use serde::{Deserialize, Serialize};

/// The two kinds of note Keep has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Note,
    List,
}

/// One line of a checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub text: String,
    #[serde(default)]
    pub checked: bool,
    /// Under the nearest item above that is not itself indented.
    #[serde(default)]
    pub indented: bool,
}

/// What a note says, as its file shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Text(String),
    List(Vec<Item>),
}

impl Content {
    pub fn kind(&self) -> Kind {
        match self {
            Content::Text(_) => Kind::Note,
            Content::List(_) => Kind::List,
        }
    }

    /// The first line with anything on it: an untitled note's file name.
    pub fn first_line(&self) -> &str {
        match self {
            Content::Text(t) => t.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(""),
            Content::List(items) => items
                .iter()
                .map(|i| i.text.trim())
                .find(|t| !t.is_empty())
                .unwrap_or(""),
        }
    }
}

/// A text note's text as a file shows it.
pub fn text(raw: &str) -> String {
    raw.replace("\r\n", "\n")
}

/// A checklist item's text as its line shows it.
pub fn item_text(raw: &str) -> String {
    raw.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

/// The file for `content`. Text ends with one newline that is not part of
/// the note, as an editor leaves a file; an empty note is an empty file.
pub fn render(content: &Content) -> String {
    match content {
        Content::Text(t) if t.is_empty() => String::new(),
        Content::Text(t) => format!("{t}\n"),
        Content::List(items) => {
            let mut out = String::new();
            for (n, item) in items.iter().enumerate() {
                // The first line has nothing to be under.
                if item.indented && n > 0 {
                    out.push_str("    ");
                }
                out.push_str(if item.checked { "- [x]" } else { "- [ ]" });
                if !item.text.is_empty() {
                    out.push(' ');
                    out.push_str(&item.text);
                }
                out.push('\n');
            }
            out
        }
    }
}

/// A checkbox line's state and text: `- [ ] text`, with `*` or `+` for the
/// dash and `X` for the tick.
fn checkbox(line: &str) -> Option<(bool, &str)> {
    let rest = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))?;
    let (checked, rest) = if let Some(r) = rest.strip_prefix("[ ]") {
        (false, r)
    } else {
        (true, rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]"))?)
    };
    // `- [ ]text` is text that starts with a bracket, not a checkbox.
    (rest.is_empty() || rest.starts_with(' ')).then(|| (checked, rest.trim()))
}

/// The file of a note of `kind`, read back. A checklist takes any line: a
/// bullet or a bare line of text is an item not yet ticked.
pub fn parse(kind: Kind, file: &str) -> Content {
    match kind {
        Kind::Note => {
            let t = text(file);
            Content::Text(t.strip_suffix('\n').map(str::to_string).unwrap_or(t))
        }
        Kind::List => {
            let mut items: Vec<Item> = Vec::new();
            for line in file.lines() {
                let body = line.trim();
                if body.is_empty() {
                    continue;
                }
                let indent: usize = line
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .map(|c| if c == '\t' { 4 } else { 1 })
                    .sum();
                let (checked, text) = checkbox(body).unwrap_or_else(|| {
                    let bare = body
                        .strip_prefix("- ")
                        .or_else(|| body.strip_prefix("* "))
                        .or_else(|| body.strip_prefix("+ "))
                        .unwrap_or(body);
                    (false, bare.trim())
                });
                items.push(Item {
                    text: text.to_string(),
                    checked,
                    indented: indent >= 2 && !items.is_empty(),
                });
            }
            Content::List(items)
        }
    }
}

/// A file no note is tied to yet: a checklist when every line of it is a
/// checkbox, else text.
pub fn parse_new(file: &str) -> Content {
    let mut lines = file.lines().map(str::trim).filter(|l| !l.is_empty()).peekable();
    if lines.peek().is_some() && lines.all(|l| checkbox(l).is_some()) {
        parse(Kind::List, file)
    } else {
        parse(Kind::Note, file)
    }
}

/// Texts at least this alike are one item, reworded.
const ALIKE: f64 = 0.5;

/// How alike two lines are, from 0 to 1: one inside the other counts as
/// words added or taken away, else it is the share of characters an edit
/// leaves alone.
pub fn alike(a: &str, b: &str) -> f64 {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    if short.len() >= 3 && long.windows(short.len()).any(|w| w == short.as_slice()) {
        return 1.0 - (long.len() - short.len()) as f64 / (2 * long.len()) as f64;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = diagonal + usize::from(ca != cb);
            diagonal = row[j + 1];
            row[j + 1] = cost.min(diagonal + 1).min(row[j] + 1);
        }
    }
    1.0 - row[b.len()] as f64 / a.len().max(b.len()) as f64
}

/// Which item of `base` each item of `local` is, if any: the same text
/// first (in order, wherever it moved), then the most alike of the rest.
/// Lines with little in common stay apart, and read as one item removed and
/// one added.
pub fn pair(base: &[Item], local: &[Item]) -> Vec<Option<usize>> {
    let mut of_local: Vec<Option<usize>> = vec![None; local.len()];
    let mut taken = vec![false; base.len()];
    for (l, it) in local.iter().enumerate() {
        let mut same = (0..base.len()).filter(|&b| !taken[b] && base[b].text == it.text);
        if let Some(b) = same.next() {
            taken[b] = true;
            of_local[l] = Some(b);
        }
    }
    let mut candidates: Vec<(f64, usize, usize)> = Vec::new();
    for (l, it) in local.iter().enumerate().filter(|(l, _)| of_local[*l].is_none()) {
        for (b, k) in base.iter().enumerate().filter(|(b, _)| !taken[*b]) {
            let score = alike(&k.text, &it.text);
            if score >= ALIKE {
                candidates.push((score, l, b));
            }
        }
    }
    candidates.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)));
    for (_, l, b) in candidates {
        if of_local[l].is_none() && !taken[b] {
            taken[b] = true;
            of_local[l] = Some(b);
        }
    }
    of_local
}

/// How much of one note another is, from 0 to 1: the lines they share, of
/// the longer of the two (for notes of up to three lines, how alike their
/// text is). What tells a renamed file from a new one.
pub fn likeness(a: &Content, b: &Content) -> f64 {
    if a.kind() != b.kind() {
        return 0.0;
    }
    let (a, b) = (render(a), render(b));
    let lines = |s: &str| -> Vec<String> {
        s.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    };
    let (a, mut b) = (lines(&a), lines(&b));
    let longer = a.len().max(b.len());
    if longer == 0 {
        return 1.0;
    }
    // A line or two is too little to count lines of: an edit to a
    // one-line note would leave nothing shared.
    if longer <= 3 {
        return alike(&a.join("\n"), &b.join("\n"));
    }
    let mut shared = 0;
    for line in &a {
        if let Some(at) = b.iter().position(|l| l == line) {
            b.swap_remove(at);
            shared += 1;
        }
    }
    shared as f64 / longer as f64
}

/// Why an edited file is not taken at its word, if it is not: an emptied or
/// cut-off file looks like a deliberate edit, and is far more often a failed
/// save or a half-written copy. `sync --yes` sends it all the same.
pub fn suspicious(base: &Content, local: &Content) -> Option<&'static str> {
    match (base, local) {
        (Content::Text(b), Content::Text(l)) => {
            let (b, l) = (b.trim(), l.trim());
            if b.is_empty() {
                None
            } else if l.is_empty() {
                Some("the file was emptied")
            } else if b.starts_with(l) && l.len() * 2 < b.len() && b[l.len()..].lines().count() > 3 {
                Some("the file was cut off: more than half its text is gone from the end")
            } else {
                None
            }
        }
        (Content::List(b), Content::List(l)) => {
            let kept = pair(b, l).iter().flatten().count();
            let removed = b.len() - kept;
            if !b.is_empty() && l.is_empty() {
                Some("the file was emptied")
            } else if removed > 3 && removed * 2 > b.len() {
                Some("most of the checklist's lines were removed at once")
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str, checked: bool, indented: bool) -> Item {
        Item {
            text: text.into(),
            checked,
            indented,
        }
    }

    #[test]
    fn a_text_note_is_its_text_and_one_newline() {
        for text in [
            "",
            "one line",
            "two\nlines",
            "ends with a newline\n",
            "\n",
            "- [ ] not a list here",
        ] {
            let content = Content::Text(text.to_string());
            assert_eq!(parse(Kind::Note, &render(&content)), content, "{text:?}");
        }
        assert_eq!(render(&Content::Text("a\nb".into())), "a\nb\n");
        assert_eq!(render(&Content::Text(String::new())), "");
        // An editor that leaves no final newline changes nothing.
        assert_eq!(parse(Kind::Note, "a\nb"), Content::Text("a\nb".into()));
        assert_eq!(parse(Kind::Note, "a\r\nb\r\n"), Content::Text("a\nb".into()));
    }

    #[test]
    fn a_checklist_is_checkbox_lines_indented_for_nesting() {
        let content = Content::List(vec![
            item("Oat milk", false, false),
            item("Rye bread", true, false),
            item("The dark one", false, true),
            item("Sliced", true, true),
            item("", false, false),
        ]);
        let file = render(&content);
        assert_eq!(
            file,
            "- [ ] Oat milk\n- [x] Rye bread\n    - [ ] The dark one\n    - [x] Sliced\n- [ ]\n"
        );
        assert_eq!(parse(Kind::List, &file), content);
    }

    #[test]
    fn a_checklist_reads_what_people_type() {
        let file = "* [X] Star\n\n\t- [ ] Tabbed\n  + [ ] Two spaces\n- A bullet\nA bare line\n- [ ]tight\n";
        assert_eq!(
            parse(Kind::List, file),
            Content::List(vec![
                item("Star", true, false),
                item("Tabbed", false, true),
                item("Two spaces", false, true),
                item("A bullet", false, false),
                item("A bare line", false, false),
                item("[ ]tight", false, false),
            ])
        );
        // The first line has nothing to be under.
        assert_eq!(
            parse(Kind::List, "    - [ ] First\n"),
            Content::List(vec![item("First", false, false)])
        );
    }

    #[test]
    fn a_new_file_is_a_checklist_only_when_every_line_is_a_checkbox() {
        assert_eq!(parse_new("- [ ] a\n- [x] b\n").kind(), Kind::List);
        assert_eq!(parse_new("- [ ] a\nsome text\n").kind(), Kind::Note);
        assert_eq!(parse_new("- a\n- b\n").kind(), Kind::Note);
        assert_eq!(parse_new(""), Content::Text(String::new()));
    }

    #[test]
    fn what_a_file_cannot_show_is_normalised() {
        assert_eq!(text("a\r\nb"), "a\nb");
        assert_eq!(item_text("two\nlines"), "two lines");
    }

    #[test]
    fn lines_pair_by_text_then_by_likeness() {
        let base = [
            item("Milk", false, false),
            item("Bread", false, false),
            item("Eggs", false, false),
        ];
        let local = [
            item("Eggs", true, false),
            item("Oat milk", false, false),
            item("Call the plumber", false, false),
        ];
        // Eggs moved and was ticked; Milk was reworded; Bread went and a line came.
        assert_eq!(pair(&base, &local), vec![Some(2), Some(0), None]);
        // Two lines of one text are two items, in order.
        let twins = [item("Milk", false, false), item("Milk", true, false)];
        assert_eq!(pair(&twins, &twins), vec![Some(0), Some(1)]);
    }

    #[test]
    fn likeness_is_the_share_of_lines_kept() {
        let a = Content::Text("one\ntwo\nthree\nfour".into());
        assert_eq!(likeness(&a, &a), 1.0);
        assert_eq!(likeness(&a, &Content::Text("one\ntwo\nthree\nnew".into())), 0.75);
        assert_eq!(likeness(&a, &Content::Text("else".into())), 0.0);
        assert_eq!(
            likeness(&Content::Text(String::new()), &Content::Text(String::new())),
            1.0
        );
        assert_eq!(likeness(&a, &Content::List(vec![])), 0.0);
        let short = Content::Text("hello".into());
        assert!(likeness(&short, &Content::Text("hello, and edited".into())) > 0.5);
        assert!(likeness(&short, &Content::Text("nothing in common".into())) < 0.5);
    }

    #[test]
    fn an_emptied_or_cut_off_file_is_suspicious() {
        let long = Content::Text("one\ntwo\nthree\nfour\nfive\nsix\nseven\neight".into());
        assert!(suspicious(&long, &Content::Text(String::new())).is_some());
        assert!(suspicious(&long, &Content::Text("\n".into())).is_some());
        assert!(suspicious(&long, &Content::Text("one\ntwo".into())).is_some());
        // An edit, a shorter rewrite and a trimmed tail are none of that.
        assert_eq!(
            suspicious(&long, &Content::Text("one\ntwo\nthree\nfour\nfive\nsix".into())),
            None
        );
        assert_eq!(suspicious(&long, &Content::Text("rewritten".into())), None);
        assert_eq!(
            suspicious(&Content::Text(String::new()), &Content::Text("new".into())),
            None
        );

        let items: Vec<Item> = (0..8)
            .map(|n| item(&format!("Item number {n}"), false, false))
            .collect();
        let list = Content::List(items.clone());
        assert!(suspicious(&list, &Content::List(vec![])).is_some());
        assert!(suspicious(&list, &Content::List(items[..3].to_vec())).is_some());
        assert_eq!(suspicious(&list, &Content::List(items[..5].to_vec())), None);
    }
}
