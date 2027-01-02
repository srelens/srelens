//! What each kind of resource is to the list screen: a row of data.
//!
//! The screen ([`crate::resources`]) names no kind. It is handed one of these
//! and draws it, so a kind is added here, as a line of a table a reviewer can
//! read, and not as a screen of its own.
//!
//! **The columns are the current app's** (`columns.tsx` in
//! `packages/ui-next/src/lib/kinds`), key for key and in its order, so a list
//! reads the same in both apps while both ship (#1172). A column's key is the
//! field of the row as the capability answers it; a test below asks the real
//! capabilities and fails on a key they do not send.
//!
//! **So is the order of a column** ([`Column::order`]): the columns the
//! current app lets a reader order by, compared as it compares them. One
//! thing is put right on the way: a capacity is ordered by its size, where
//! the current app orders the text of the quantity.
//!
//! **Events are the exception to both.** An event has no name a reader
//! knows it by, so its reason stands first, where every list has what a row
//! is called, and when it was last seen stands last, where every list has
//! an age: the current app and the design each begin with another column.
//! The cluster sends events in no order, so they start newest first
//! ([`Kind::arrange`]).
//!
//! **A screen can stand for more than one kind** ([`on`]): Jobs and
//! CronJobs share the one the navigation calls by both names, and a reader
//! switches between them above the list.
//!
//! **A kind need not be a Kubernetes resource.** Helm releases are a row of
//! this table like any other, read by their own capability. A release says
//! when it was last updated and not how old it is, so that column works the
//! age out from the stamp and orders by the instant.

use std::cmp::Ordering;

use serde_json::Value;
use srelens_kube::k8s_openapi::jiff::Timestamp;

use srelens_kube::format_age;

use crate::backend::Listed;
use crate::problems;
use crate::status::{
    cronjob_status, helm_status, job_status, node_status, phase_tone, pod_status, Tone,
};

pub struct Kind {
    /// The screen of the navigation this kind is the page of.
    pub screen: &'static str,
    /// The page's heading.
    pub title: &'static str,
    /// What one of them, and several, are called in a sentence.
    pub one: &'static str,
    pub many: &'static str,
    /// The capability that lists it.
    pub capability: &'static str,
    /// The field of that capability's answer that holds the rows.
    pub answer: &'static str,
    /// Whether it lives in a namespace. One that does not is asked for
    /// without one, and is never said to be in any.
    pub namespaced: bool,
    /// For a list no capability answers: how it is worked out from the
    /// lists of other kinds. Its `capability` and `answer` are then empty.
    pub derived: Option<Derived>,
    /// The API kind its manifest is asked for by, such as "Deployment".
    /// None for what has no manifest of its own to show.
    pub manifest: Option<&'static str>,
    pub columns: &'static [Column],
    /// What a row carries that the table has no room for, said where there
    /// is room: beside the list, about the one row a reader picked. A
    /// column's width means nothing here.
    pub facts: &'static [Column],
}

impl Kind {
    /// What kind of thing `row` is and where it lives, such as
    /// "Pod · payments", or "Node" for one that lives in no namespace.
    pub fn about(&self, row: &Value) -> String {
        let mut letters = self.one.chars();
        // A row worked out from other lists is about a thing of some kind,
        // which the row names. So is a row of a list that shows each row's
        // kind: a subject is an account, a user or a group. Such a row
        // lives where it says, which for some is nowhere.
        let own = self.derived.is_some() || self.columns.iter().any(|one| one.key == "kind");
        let one: String = match own {
            true => text(row, "kind").to_string(),
            false => letters
                .next()
                .map(|first| first.to_uppercase().chain(letters).collect())
                .unwrap_or_default(),
        };
        match text(row, "namespace") {
            namespace if (self.namespaced || own) && !namespace.is_empty() => {
                format!("{one} · {namespace}")
            }
            _ => one,
        }
    }

    /// What a reader calls `row`: what its first column shows, which is a
    /// resource's name and an event's reason.
    pub fn name(&self, row: &Value) -> String {
        self.columns[0].show(row).0
    }

    /// The column that takes the room the others leave: a sentence, or
    /// the first.
    pub fn filling(&self) -> usize {
        let sentence = self.columns.iter().position(|column| column.sentence);
        sentence.unwrap_or(0)
    }

    /// The sentence this kind says of `row`, when it has one to say: what
    /// its table cuts short, for wherever there is room to read it whole.
    pub fn note(&self, row: &Value) -> Option<String> {
        let sentence = self.columns.iter().find(|column| column.sentence)?;
        Some(sentence.show(row).0).filter(|said| said != NOTHING)
    }

    /// Put `rows` in the order a reader starts from: as the cluster sent
    /// them, unless a column leads, and then by that column. An order a
    /// reader gives the list goes back to this one.
    pub fn arrange(&self, rows: &mut [Value]) {
        if let Some(leads) = self.columns.iter().find(|column| column.leads) {
            // Rows alike in it stay as the cluster sent them.
            rows.sort_by_cached_key(|row| Leading(leads.order(row)));
        }
    }

    /// Everything this kind says of `row` but its name and its namespace,
    /// each under its heading: its columns in order, then its other facts.
    pub fn says(&self, row: &Value) -> Vec<(&'static str, String)> {
        let shown = self.columns.iter().skip(1).chain(self.facts);
        shown
            .filter(|column| column.key != "namespace" && !column.sentence)
            .map(|column| (column.heading, column.show(row).0))
            .collect()
    }
}

/// What a read of a list came back with, or why it did not.
pub type Read = Result<Listed, String>;

/// How a list is worked out from the lists of other kinds.
pub struct Derived {
    /// The screens of the kinds it is worked out from. Each is read for the
    /// cluster and the namespaces this list is asked for.
    pub from: &'static [&'static str],
    /// What those reads add up to, given in the order of `from`.
    pub read: fn(Vec<Read>) -> Read,
    /// How many rows there are, as this list says it: the rows of the last
    /// read, and whether that read was whole.
    pub counted: fn(&[&Value], bool) -> String,
}

pub struct Column {
    /// The field of a row this column shows, and the column's own key.
    pub key: &'static str,
    pub heading: &'static str,
    pub width: f32,
    cell: Cell,
    sorts: bool,
    /// Whether it is a sentence, such as an event's message: it takes the
    /// room the kind's other columns leave, and is given whole
    /// ([`Kind::note`]) where there is room to read it.
    sentence: bool,
    /// Whether the kind's rows start in this column's order.
    leads: bool,
}

/// What a row is ordered by in the column that leads, as a key to sort by.
struct Leading(Order);

impl PartialEq for Leading {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Leading {}

impl PartialOrd for Leading {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Leading {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.compare(&other.0)
    }
}

/// What a row is ordered by in one column.
#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    Number(f64),
    Text(String),
    /// How old, as the row says it, and when it was made, which tells apart
    /// two rows that say the same.
    Age {
        seconds: i64,
        created: String,
    },
}

impl Order {
    /// Where this stands against `other` in ascending order: the current
    /// app's comparison (`Table.tsx` in `packages/ui-kit`).
    pub fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.total_cmp(b),
            (
                Self::Age { seconds, created },
                Self::Age {
                    seconds: other_seconds,
                    created: made,
                },
            ) => seconds
                .cmp(other_seconds)
                // Made later is younger.
                .then_with(|| made.cmp(created)),
            // A column that is a number in one row and nothing in another.
            (a, b) => natural(&a.said(), &b.said()),
        }
    }

    fn said(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Text(text) => text.clone(),
            Self::Age { .. } => String::new(),
        }
    }
}

/// Text as a reader orders it: whatever its case, and a run of digits as the
/// number it writes, so `api-2` comes before `api-10`.
// ponytail: letters compare one by one, lowercased. The current app's
// collator also folds accents; fold them here when a name with one turns up.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let by = match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y) = (digits(&mut a), digits(&mut b));
                x.len().cmp(&y.len()).then_with(|| x.cmp(&y))
            }
            (Some(x), Some(y)) => {
                a.next();
                b.next();
                x.to_lowercase().cmp(y.to_lowercase())
            }
        };
        if by != Ordering::Equal {
            return by;
        }
    }
}

/// The run of digits `from` stands at, without the zeros it leads with.
fn digits(from: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut run = String::new();
    while let Some(digit) = from.next_if(char::is_ascii_digit) {
        if digit != '0' || !run.is_empty() {
            run.push(digit);
        }
    }
    run
}

/// A compact age (`45s`, `3m`, `2h`, `300d`, `1y`) in seconds, and -1 for
/// anything else, which puts it below every real age (`ageSeconds` in
/// `packages/core/src/lib/age.ts`).
pub fn age_seconds(age: &str) -> i64 {
    let age = age.trim();
    let Some((unit, count)) = age
        .char_indices()
        .next_back()
        .map(|(at, _)| (&age[at..], &age[..at]))
    else {
        return -1;
    };
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "y" => 86_400 * 365,
        _ => return -1,
    };
    match count.bytes().all(|digit| digit.is_ascii_digit()) {
        true => count.parse::<i64>().map_or(-1, |count| count * unit),
        false => -1,
    }
}

enum Cell {
    /// The field as it is: a text or a number.
    Plain,
    /// The field as it is, ordered by how old the row is.
    Age,
    /// A storage quantity, said in the nearest unit and ordered by its size.
    Size,
    /// The field is a stamp: how long ago that was, ordered by when. For a
    /// row that says when and not how old.
    Since,
    /// A verb's column in a matrix: the field is the verb where the row
    /// allows it. The cell says the verb and is drawn as a mark.
    Mark,
    /// The row through a wording of the column's own. With a tone, the cell
    /// is a status: a dot in that tone before the word.
    Worded(fn(&Value) -> (String, Option<Tone>)),
}

/// What stands in a cell that has nothing to say.
const NOTHING: &str = "—";

impl Column {
    /// Whether a reader can order the list by this column.
    pub fn sorts(&self) -> bool {
        self.sorts
    }

    /// What `row` is ordered by in this column: a number as a number, a
    /// wording by the word it shows, an age by how old, and nothing as the
    /// empty text, before everything.
    pub fn order(&self, row: &Value) -> Order {
        match self.cell {
            Cell::Age => Order::Age {
                seconds: age_seconds(text(row, "age")),
                created: text(row, "created").to_string(),
            },
            // By the instant itself, later first as a younger age is, and
            // not by how long ago that is now: an order that moved with the
            // clock would not be one. One that says no time is before every
            // one that does.
            Cell::Since => Order::Age {
                seconds: text(row, self.key)
                    .parse::<Timestamp>()
                    .map_or(i64::MIN, |at| -at.as_second()),
                created: String::new(),
            },
            // One that says no size is smaller than any that does.
            Cell::Size => Order::Number(bytes_of(text(row, self.key)).unwrap_or(-1.)),
            Cell::Worded(say) => {
                let word = say(row).0;
                Order::Text(if word == NOTHING { String::new() } else { word })
            }
            Cell::Plain | Cell::Mark => match row.get(self.key) {
                Some(Value::Number(number)) => Order::Number(number.as_f64().unwrap_or(0.)),
                Some(Value::String(text)) => Order::Text(text.clone()),
                _ => Order::Text(String::new()),
            },
        }
    }

    /// What `row` shows in this column, and the tone of a status.
    pub fn show(&self, row: &Value) -> (String, Option<Tone>) {
        match self.cell {
            Cell::Worded(say) => say(row),
            Cell::Size => (storage_size(text(row, self.key)), None),
            // ponytail: as old as the last time the cell was drawn, where
            // every other age is as old as the read. Both go with the watch.
            Cell::Since => {
                let ago = since(text(row, self.key), Timestamp::now());
                (ago.map_or(NOTHING.to_string(), format_age), None)
            }
            Cell::Plain | Cell::Age | Cell::Mark => {
                let said = match row.get(self.key) {
                    Some(Value::String(text)) if !text.is_empty() => text.clone(),
                    Some(Value::Number(number)) => number.to_string(),
                    _ => NOTHING.to_string(),
                };
                (said, None)
            }
        }
    }
}

const fn plain(key: &'static str, heading: &'static str, width: f32) -> Column {
    Column {
        key,
        heading,
        width,
        cell: Cell::Plain,
        sorts: true,
        sentence: false,
        leads: false,
    }
}

/// A verb's column of a matrix.
const fn mark(verb: &'static str, width: f32) -> Column {
    let mut column = plain(verb, verb, width);
    column.cell = Cell::Mark;
    column
}

impl Column {
    /// Whether a cell of this column that says `said` is a mark drawn for
    /// the verb allowed, or for the verb not. None where the column is of
    /// words, drawn as they are.
    pub fn marked(&self, said: &str) -> Option<bool> {
        matches!(self.cell, Cell::Mark).then(|| said != NOTHING)
    }

    /// A column the current app does not let a reader order by.
    const fn fixed(mut self) -> Self {
        self.sorts = false;
        self
    }

    /// A sentence. It has no order a reader would look for.
    const fn sentence(mut self) -> Self {
        self.sentence = true;
        self.fixed()
    }

    /// The column a kind's rows start in the order of.
    const fn leading(mut self) -> Self {
        self.leads = true;
        self
    }
}

const fn worded(
    key: &'static str,
    heading: &'static str,
    width: f32,
    say: fn(&Value) -> (String, Option<Tone>),
) -> Column {
    Column {
        key,
        heading,
        width,
        cell: Cell::Worded(say),
        sorts: true,
        sentence: false,
        leads: false,
    }
}

/// The first column takes whatever width the others leave.
const NAME: Column = plain("name", "Name", 260.);
const NAMESPACE: Column = plain("namespace", "Namespace", 180.);
// ponytail: the age is as old as the read. A live age comes with the watch,
// from the row's creation time.
const AGE: Column = Column {
    cell: Cell::Age,
    ..plain("age", "Age", 80.)
};

/// How many seconds before `now` the stamp `stamp` is, or nothing for a
/// text that is no stamp.
fn since(stamp: &str, now: Timestamp) -> Option<i64> {
    let then: Timestamp = stamp.parse().ok()?;
    Some(now.duration_since(then).as_secs())
}

/// A text field of a row; empty when the row has none.
fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A status word in the tone `tone` gives it, or nothing for no word.
fn status(word: &str, tone: Tone) -> (String, Option<Tone>) {
    match word {
        "" => (NOTHING.to_string(), None),
        word => (word.to_string(), Some(tone)),
    }
}

/// An event's type. A warning is toned as one; any other is a word.
fn event_type(row: &Value) -> (String, Option<Tone>) {
    let tone = match text(row, "type") {
        "Warning" => Tone::Warning,
        _ => Tone::Neutral,
    };
    status(text(row, "type"), tone)
}

fn count(row: &Value, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn job(row: &Value) -> (String, Option<Tone>) {
    let (word, tone) = job_status(count(row, "failed"), count(row, "active"));
    (word.to_string(), Some(tone))
}

/// Helm's own word for a release, in the current app's tone for it.
fn release(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "status");
    status(word, helm_status(word))
}

/// A release's chart with its version, as `helm list` and the current app
/// say it.
fn chart(row: &Value) -> (String, Option<Tone>) {
    let said = match (text(row, "chart"), text(row, "chartVersion")) {
        ("", _) => NOTHING.to_string(),
        (name, "") => name.to_string(),
        (name, version) => format!("{name}-{version}"),
    };
    (said, None)
}

fn cronjob(row: &Value) -> (String, Option<Tone>) {
    let suspended = row.get("suspended") == Some(&Value::Bool(true));
    let (word, tone) = cronjob_status(suspended);
    (word.to_string(), Some(tone))
}

fn node(row: &Value) -> (String, Option<Tone>) {
    let cordoned = row.get("unschedulable") == Some(&Value::Bool(true));
    let (word, tone) = node_status(text(row, "status"), cordoned);
    (word, Some(tone))
}

/// kubectl's word for a pod, worked out for a row that brings none.
fn pod(row: &Value) -> (String, Option<Tone>) {
    let (word, tone) = pod_status(
        text(row, "phase"),
        text(row, "status"),
        text(row, "waitingReason"),
    );
    (word, Some(tone))
}

fn phase(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "phase");
    status(word, phase_tone(word))
}

/// A namespace's labels as `key=value`, by key. The one every namespace is
/// given by the cluster, which only repeats its name, is left out.
fn labels(row: &Value) -> (String, Option<Tone>) {
    let mut said: Vec<String> = row
        .get("labels")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(key, _)| *key != "kubernetes.io/metadata.name")
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect();
    said.sort();
    match said.is_empty() {
        true => (NOTHING.to_string(), None),
        false => (said.join(", "), None),
    }
}

fn hosts(row: &Value) -> (String, Option<Tone>) {
    match text(row, "hosts") {
        "" => ("*".to_string(), None),
        hosts => (hosts.to_string(), None),
    }
}

/// A claim that is bound is as well as a claim gets.
fn claim_status(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "status");
    status(
        word,
        phase_tone(if word == "Bound" { "Ready" } else { word }),
    )
}

/// A volume is well bound, and well waiting for a claim.
fn volume_status(row: &Value) -> (String, Option<Tone>) {
    let word = text(row, "status");
    let well = matches!(word, "Bound" | "Available");
    status(word, phase_tone(if well { "Ready" } else { word }))
}

fn default(row: &Value) -> (String, Option<Tone>) {
    match row.get("default") == Some(&Value::Bool(true)) {
        true => ("Default".to_string(), Some(Tone::Success)),
        false => (NOTHING.to_string(), None),
    }
}

/// The kind whose list is the page of `screen`, when it is a list: the
/// first of them, for a screen that stands for more than one.
pub fn of(screen: &str) -> Option<&'static Kind> {
    on(screen).next()
}

/// The kinds `screen` stands for, in the order a reader switches between
/// them. Nearly every screen stands for one.
pub fn on(screen: &str) -> impl Iterator<Item = &'static Kind> + '_ {
    let all = KINDS.iter().chain([&PROBLEMS, &SUBJECTS]);
    all.filter(move |kind| kind.screen == screen)
}

/// A storage quantity as a reader says it (`formatStorageSize` in
/// `packages/core/src/lib/storage.ts`): the nearest binary unit, at most one
/// decimal place.
pub fn storage_size(quantity: &str) -> String {
    if quantity.is_empty() {
        return NOTHING.to_string();
    }
    let Some(bytes) = bytes_of(quantity) else {
        return quantity.to_string();
    };
    for (unit, power) in [("Pi", 50), ("Ti", 40), ("Gi", 30), ("Mi", 20), ("Ki", 10)] {
        let factor = 2f64.powi(power);
        if bytes >= factor {
            let value = format!("{:.1}", bytes / factor);
            return format!("{}{unit}", value.strip_suffix(".0").unwrap_or(&value));
        }
    }
    format!("{bytes}")
}

/// A Kubernetes quantity in bytes: a number, then a binary or decimal unit
/// or none. `None` for anything else.
fn bytes_of(quantity: &str) -> Option<f64> {
    let quantity = quantity.trim();
    let digits = quantity
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(quantity.len());
    let (number, unit) = (&quantity[..digits], quantity[digits..].trim_start());
    if !unit.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let factor = match unit {
        "Ki" => 2f64.powi(10),
        "Mi" => 2f64.powi(20),
        "Gi" => 2f64.powi(30),
        "Ti" => 2f64.powi(40),
        "Pi" => 2f64.powi(50),
        "Ei" => 2f64.powi(60),
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        // No unit, or one nobody knows: the number as it stands.
        _ => 1.,
    };
    number.parse::<f64>().ok().map(|number| number * factor)
}

/// Who there is to ask about in the access explorer: every ServiceAccount,
/// and the Users and Groups that a binding names (they are not objects in
/// Kubernetes, so a binding is the only place one is written down).
///
/// A list like any other, but not a kind of resource: it has no manifest,
/// and it is asked of the cluster whatever namespaces a reader chose.
pub static SUBJECTS: Kind = Kind {
    screen: "access",
    title: "Access explorer",
    one: "subject",
    many: "subjects",
    capability: "k8s.rbacSubjects",
    answer: "subjects",
    namespaced: false,
    derived: None,
    manifest: None,
    columns: &[
        NAME,
        plain("kind", "Kind", 160.),
        // A ServiceAccount's; a User or a Group is in none.
        worded("namespace", "Namespace", 180., |row| {
            let namespace = Some(text(row, "namespace")).filter(|one| !one.is_empty());
            (namespace.unwrap_or(NOTHING).to_string(), None)
        }),
    ],
    facts: &[],
};

/// What a subject may do, as the access explorer shows it once one is
/// picked: a row for each resource in each place ([`crate::access::permissions`]).
/// No capability lists it: whoever shows the list gives it its rows.
pub static PERMISSIONS: Kind = Kind {
    screen: "",
    title: "Permissions",
    one: "permission",
    many: "permissions",
    capability: "",
    answer: "",
    namespaced: false,
    derived: None,
    manifest: None,
    columns: &[
        plain("name", "Resource", 200.),
        // What limits a verb is read before it.
        plain("scope", "Scope", 120.),
        plain("names", "Only named", 110.),
        mark("get", 64.),
        mark("list", 64.),
        mark("watch", 72.),
        mark("create", 72.),
        mark("update", 72.),
        mark("delete", 72.),
        // On the row: a rule for a verb with no column, impersonate or
        // patch, is not a rule for nothing, and a filter finds it.
        plain("other", "Other", 110.),
        plain("by", "Granted by", 200.),
    ],
    facts: &[plain("via", "Granted by", 0.)],
};

/// The bindings that name a subject, or a group it is in
/// ([`crate::access::bindings`]).
pub static BINDINGS: Kind = Kind {
    title: "Bindings",
    one: "binding",
    many: "bindings",
    screen: "",
    capability: "",
    answer: "",
    namespaced: false,
    derived: None,
    manifest: None,
    columns: &[
        plain("name", "Binding", 220.),
        plain("kind", "Kind", 170.),
        plain("scope", "Scope", 160.),
        plain("role", "Role", 220.),
        // A binding to a role that is not there grants nothing, and one to
        // a role that could not be read grants nobody knows what.
        worded("roleState", "Role's rules", 280., |row| {
            match text(row, "roleState") {
                "found" => ("Read".to_string(), None),
                "missing" => (
                    "No such role, so it grants nothing".to_string(),
                    Some(Tone::Warning),
                ),
                "unread" => (
                    "Could not be read, so what it grants is not known".to_string(),
                    Some(Tone::Warning),
                ),
                other => (other.to_string(), None),
            }
        }),
        plain("through", "Through", 260.),
    ],
    facts: &[],
};

/// What is wrong in the cluster: no capability's answer, but what the pods,
/// the nodes and the events add up to ([`crate::problems`]), shown as a list
/// like any other. Worst first, which is the order it is worked out in.
///
/// The reason stands first, as an event's does, in the tone of how bad it
/// is; the next column says that in a word, for a reader who cannot tell
/// the tones apart.
pub static PROBLEMS: Kind = Kind {
    screen: "problems",
    title: "Problems",
    one: "problem",
    many: "problems",
    capability: "",
    answer: "",
    // The pods and the events are of the chosen namespaces; the nodes are
    // the cluster's.
    namespaced: true,
    derived: Some(Derived {
        from: &problems::FROM,
        read: problems::read_now,
        counted: problems::counted,
    }),
    manifest: None,
    columns: &[
        worded("reason", "Problem", 240., problem),
        // No order of its own: its words do not sort from worst to least.
        worded("severity", "Severity", 100., severity).fixed(),
        worded("object", "Resource", 280., problem_of),
        worded("namespace", "Namespace", 150., problem_in),
        worded("detail", "Details", 280., details).sentence(),
        AGE,
    ],
    facts: &[worded("warning", "Warnings", 0., warned)],
};

/// A problem's reason, in the tone of how bad it is.
fn problem(row: &Value) -> (String, Option<Tone>) {
    let tone = match text(row, "severity") {
        "critical" => Tone::Danger,
        "warning" => Tone::Warning,
        _ => Tone::Neutral,
    };
    status(text(row, "reason"), tone)
}

/// How bad a problem is, in a word. A warning about what is fine now, or
/// gone, is an earlier one.
fn severity(row: &Value) -> (String, Option<Tone>) {
    let word = match text(row, "severity") {
        "critical" => "Critical",
        "warning" => "Warning",
        "unknown" => "Unknown",
        "past" => "Earlier",
        _ => NOTHING,
    };
    (word.to_string(), None)
}

/// What a problem is about: its kind and its name, and whose kind it is
/// when it is not Kubernetes' own.
fn problem_of(row: &Value) -> (String, Option<Tone>) {
    let (kind, name) = (text(row, "kind"), text(row, "object"));
    let said = match text(row, "group") {
        "" => format!("{kind} {name}"),
        group => format!("{kind} {name} ({group})"),
    };
    (said, None)
}

/// Where a problem is. A node's is in no namespace, as the current app
/// says it.
fn problem_in(row: &Value) -> (String, Option<Tone>) {
    let said = match text(row, "namespace") {
        "" => "Cluster-scoped",
        namespace => namespace,
    };
    (said.to_string(), None)
}

/// What a problem says of itself, and how often its warnings were given
/// when that is more than once (the current app's Details).
fn details(row: &Value) -> (String, Option<Tone>) {
    let detail = match text(row, "detail") {
        "" => NOTHING,
        detail => detail,
    };
    let said = match row["count"].as_i64() {
        Some(times) if times > 1 => format!("{detail} · {times} occurrences"),
        _ => detail.to_string(),
    };
    (said, None)
}

/// The recent warnings about a pod or node that has a problem of its own.
fn warned(row: &Value) -> (String, Option<Tone>) {
    let said = match text(row, "warning") {
        "" => NOTHING,
        warning => warning,
    };
    (said.to_string(), None)
}

/// In the order the navigation lists them.
pub const KINDS: &[Kind] = &[
    Kind {
        screen: "nodes",
        title: "Nodes",
        one: "node",
        many: "nodes",
        capability: "k8s.listNodes",
        answer: "nodes",
        namespaced: false,
        derived: None,
        manifest: Some("Node"),
        columns: &[
            NAME,
            worded("status", "Status", 220., node),
            plain("roles", "Roles", 160.),
            plain("internalIp", "Internal IP", 140.).fixed(),
            plain("version", "Version", 140.),
            AGE,
        ],
        facts: &[plain("taints", "Taints", 0.)],
    },
    Kind {
        screen: "namespaces",
        title: "Namespaces",
        one: "namespace",
        many: "namespaces",
        capability: "k8s.listNamespaces",
        answer: "summaries",
        namespaced: false,
        derived: None,
        manifest: Some("Namespace"),
        columns: &[
            NAME,
            worded("phase", "Status", 140., phase),
            worded("labels", "Labels", 320., labels).fixed(),
            AGE,
        ],
        facts: &[],
    },
    // An event has no name a reader knows it by: its reason stands first,
    // as the current app draws it. `age` is how long since it was last
    // seen, and the cluster sends events in no order, so that column leads.
    Kind {
        screen: "events",
        title: "Events",
        one: "event",
        many: "events",
        capability: "k8s.listEvents",
        answer: "events",
        namespaced: true,
        derived: None,
        manifest: None,
        columns: &[
            // Narrow enough that all seven are in view in the window the
            // app opens with, with the message at more than its least.
            plain("reason", "Reason", 160.),
            worded("type", "Type", 100., event_type),
            plain("object", "Object", 260.),
            plain("namespace", "Namespace", 150.),
            plain("message", "Message", 280.).sentence(),
            plain("count", "Count", 70.),
            Column {
                heading: "Last seen",
                width: 100.,
                ..AGE
            }
            .leading(),
        ],
        facts: &[
            plain("source", "Source", 0.),
            plain("firstAge", "First seen", 0.),
        ],
    },
    Kind {
        screen: "pods",
        title: "Pods",
        one: "pod",
        many: "pods",
        capability: "k8s.listPods",
        answer: "pods",
        namespaced: true,
        derived: None,
        manifest: Some("Pod"),
        columns: &[
            NAME,
            NAMESPACE,
            worded("status", "Status", 190., pod),
            plain("ready", "Ready", 80.),
            plain("restarts", "Restarts", 90.),
            AGE,
        ],
        facts: &[
            plain("node", "Node", 0.),
            plain("podIp", "Pod IP", 0.),
            plain("image", "Image", 0.),
        ],
    },
    Kind {
        screen: "deployments",
        title: "Deployments",
        one: "deployment",
        many: "deployments",
        capability: "k8s.listDeployments",
        answer: "deployments",
        namespaced: true,
        derived: None,
        manifest: Some("Deployment"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("ready", "Ready", 80.),
            plain("upToDate", "Up-to-date", 100.),
            plain("available", "Available", 100.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "statefulsets",
        title: "StatefulSets",
        one: "StatefulSet",
        many: "StatefulSets",
        capability: "k8s.listStatefulSets",
        answer: "statefulsets",
        namespaced: true,
        derived: None,
        manifest: Some("StatefulSet"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("ready", "Ready", 80.),
            plain("updated", "Updated", 90.),
            plain("service", "Service", 200.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "daemonsets",
        title: "DaemonSets",
        one: "DaemonSet",
        many: "DaemonSets",
        capability: "k8s.listDaemonSets",
        answer: "daemonsets",
        namespaced: true,
        derived: None,
        manifest: Some("DaemonSet"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("desired", "Desired", 80.),
            plain("current", "Current", 80.),
            plain("ready", "Ready", 80.),
            plain("upToDate", "Up-to-date", 100.),
            plain("available", "Available", 100.),
            AGE,
        ],
        facts: &[],
    },
    // The current app orders these two by name, namespace and age alone.
    // A Job's status is worded from two of its fields; the column is keyed
    // by the one that decides it first.
    Kind {
        screen: "jobs",
        title: "Jobs",
        one: "job",
        many: "jobs",
        capability: "k8s.listJobs",
        answer: "jobs",
        namespaced: true,
        derived: None,
        manifest: Some("Job"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("completions", "Completions", 120.).fixed(),
            worded("failed", "Status", 130., job).fixed(),
            plain("duration", "Duration", 110.).fixed(),
            plain("owner", "Owner", 200.).fixed(),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "jobs",
        title: "CronJobs",
        one: "CronJob",
        many: "CronJobs",
        capability: "k8s.listCronJobs",
        answer: "cronjobs",
        namespaced: true,
        derived: None,
        manifest: Some("CronJob"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("schedule", "Schedule", 150.).fixed(),
            worded("suspended", "State", 130., cronjob).fixed(),
            plain("active", "Active", 90.).fixed(),
            plain("lastSchedule", "Last run", 110.).fixed(),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "configmaps",
        title: "ConfigMaps",
        one: "ConfigMap",
        many: "ConfigMaps",
        capability: "k8s.listConfigMaps",
        answer: "configmaps",
        namespaced: true,
        derived: None,
        manifest: Some("ConfigMap"),
        columns: &[NAME, NAMESPACE, plain("keys", "Keys", 80.), AGE],
        facts: &[],
    },
    Kind {
        screen: "secrets",
        title: "Secrets",
        one: "secret",
        many: "secrets",
        capability: "k8s.listSecrets",
        answer: "secrets",
        namespaced: true,
        derived: None,
        manifest: Some("Secret"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("type", "Type", 260.),
            plain("keys", "Keys", 80.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "services",
        title: "Services",
        one: "service",
        many: "services",
        capability: "k8s.listServices",
        answer: "services",
        namespaced: true,
        derived: None,
        manifest: Some("Service"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("type", "Type", 120.),
            plain("clusterIP", "Cluster IP", 140.),
            plain("externalIP", "External IP", 160.),
            plain("ports", "Ports", 200.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "ingresses",
        title: "Ingresses",
        one: "ingress",
        many: "ingresses",
        capability: "k8s.listIngresses",
        answer: "ingresses",
        namespaced: true,
        derived: None,
        manifest: Some("Ingress"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("class", "Class", 120.),
            worded("hosts", "Hosts", 240., hosts),
            plain("address", "Address", 160.),
            plain("ports", "Ports", 100.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "endpointslices",
        title: "EndpointSlices",
        one: "EndpointSlice",
        many: "EndpointSlices",
        capability: "k8s.listEndpointSlices",
        answer: "endpointslices",
        namespaced: true,
        derived: None,
        manifest: Some("EndpointSlice"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("addressType", "Address Type", 120.),
            plain("endpoints", "Endpoints", 100.),
            plain("ports", "Ports", 160.),
            plain("service", "Service", 200.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "networkpolicies",
        title: "NetworkPolicies",
        one: "NetworkPolicy",
        many: "NetworkPolicies",
        capability: "k8s.listNetworkPolicies",
        answer: "networkpolicies",
        namespaced: true,
        derived: None,
        manifest: Some("NetworkPolicy"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("podSelector", "Pod Selector", 240.),
            plain("ingress", "Ingress", 80.),
            plain("egress", "Egress", 80.),
            plain("policyTypes", "Policy Types", 140.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "persistentvolumeclaims",
        title: "PersistentVolumeClaims",
        one: "PersistentVolumeClaim",
        many: "PersistentVolumeClaims",
        capability: "k8s.listPersistentVolumeClaims",
        answer: "persistentvolumeclaims",
        namespaced: true,
        derived: None,
        manifest: Some("PersistentVolumeClaim"),
        columns: &[
            NAME,
            NAMESPACE,
            worded("status", "Status", 120., claim_status),
            Column {
                cell: Cell::Size,
                ..plain("capacity", "Capacity", 100.)
            },
            plain("accessModes", "Access Modes", 120.),
            plain("storageClass", "Storage Class", 160.),
            plain("volume", "Volume", 260.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "persistentvolumes",
        title: "PersistentVolumes",
        one: "PersistentVolume",
        many: "PersistentVolumes",
        capability: "k8s.listPersistentVolumes",
        answer: "persistentvolumes",
        namespaced: false,
        derived: None,
        manifest: Some("PersistentVolume"),
        columns: &[
            NAME,
            Column {
                cell: Cell::Size,
                ..plain("capacity", "Capacity", 100.)
            },
            plain("accessModes", "Access Modes", 120.),
            plain("reclaimPolicy", "Reclaim", 100.),
            worded("status", "Status", 120., volume_status),
            plain("claim", "Claim", 240.),
            plain("storageClass", "Storage Class", 160.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "storageclasses",
        title: "StorageClasses",
        one: "StorageClass",
        many: "StorageClasses",
        capability: "k8s.listStorageClasses",
        answer: "storageclasses",
        namespaced: false,
        derived: None,
        manifest: Some("StorageClass"),
        columns: &[
            NAME,
            plain("provisioner", "Provisioner", 260.),
            plain("reclaimPolicy", "Reclaim", 100.),
            plain("volumeBindingMode", "Binding Mode", 180.),
            worded("default", "Default", 110., default),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "serviceaccounts",
        title: "ServiceAccounts",
        one: "ServiceAccount",
        many: "ServiceAccounts",
        capability: "k8s.listServiceAccounts",
        answer: "serviceaccounts",
        namespaced: true,
        derived: None,
        manifest: Some("ServiceAccount"),
        columns: &[NAME, NAMESPACE, plain("secrets", "Secrets", 80.), AGE],
        facts: &[],
    },
    Kind {
        screen: "roles",
        title: "Roles",
        one: "role",
        many: "roles",
        capability: "k8s.listRoles",
        answer: "roles",
        namespaced: true,
        derived: None,
        manifest: Some("Role"),
        columns: &[NAME, NAMESPACE, plain("rules", "Rules", 80.), AGE],
        facts: &[],
    },
    Kind {
        screen: "rolebindings",
        title: "RoleBindings",
        one: "RoleBinding",
        many: "RoleBindings",
        capability: "k8s.listRoleBindings",
        answer: "rolebindings",
        namespaced: true,
        derived: None,
        manifest: Some("RoleBinding"),
        columns: &[
            NAME,
            NAMESPACE,
            plain("role", "Role", 260.),
            plain("subjects", "Subjects", 90.),
            AGE,
        ],
        facts: &[],
    },
    Kind {
        screen: "clusterroles",
        title: "ClusterRoles",
        one: "ClusterRole",
        many: "ClusterRoles",
        capability: "k8s.listClusterRoles",
        answer: "clusterroles",
        namespaced: false,
        derived: None,
        manifest: Some("ClusterRole"),
        columns: &[NAME, plain("rules", "Rules", 80.), AGE],
        facts: &[],
    },
    Kind {
        screen: "clusterrolebindings",
        title: "ClusterRoleBindings",
        one: "ClusterRoleBinding",
        many: "ClusterRoleBindings",
        capability: "k8s.listClusterRoleBindings",
        answer: "clusterrolebindings",
        namespaced: false,
        derived: None,
        manifest: Some("ClusterRoleBinding"),
        columns: &[
            NAME,
            plain("role", "Role", 260.),
            plain("subjects", "Subjects", 90.),
            AGE,
        ],
        facts: &[],
    },
    // Read from the Secrets Helm keeps its releases in. The capability
    // answers with this summary and nothing of a release's values or
    // manifest, which carry credentials: neither belongs in a list or beside
    // one.
    Kind {
        screen: "helm",
        title: "Helm releases",
        one: "Helm release",
        many: "Helm releases",
        capability: "k8s.listHelmReleases",
        answer: "releases",
        namespaced: true,
        derived: None,
        manifest: None,
        columns: &[
            Column {
                heading: "Release",
                ..NAME
            },
            NAMESPACE,
            worded("chart", "Chart", 240., chart),
            plain("revision", "Rev", 70.),
            // Wide enough for "pending-rollback".
            worded("status", "Status", 160., release),
            Column {
                cell: Cell::Since,
                ..plain("updated", "Updated", 100.)
            },
        ],
        facts: &[plain("appVersion", "App version", 0.)],
    },
];

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::k8s_openapi::jiff::Timestamp;
    use srelens_kube::test_support::{fake_api, Seen};

    use std::cmp::Ordering;

    use super::{age_seconds, of, on, since, storage_size, Order, KINDS};
    use crate::backend::Backend;
    use crate::manifest::{asks, Of};
    use crate::nav;
    use crate::status::Tone::{self, Danger, Success, Warning};

    /// The screens of the navigation that are not the plain list of one kind:
    /// each is, or will be, a screen of its own.
    const OWN: &[&str] = &[
        "overview",
        "incidents",
        "topology",
        "forwards",
        "logs",
        "terminals",
        "agent",
        "toolbox",
    ];

    #[test]
    fn every_screen_of_the_navigation_is_a_kind_or_a_screen_of_its_own() {
        let screens: Vec<_> = nav::GROUPS.iter().flat_map(|group| group.screens).collect();
        for screen in &screens {
            match of(screen.id) {
                Some(kind) => {
                    // A screen is called what its kind is, or names each of
                    // the kinds it stands for.
                    let titles: Vec<_> = on(screen.id).map(|kind| kind.title).collect();
                    match titles[..] {
                        [_] => assert_eq!(kind.title, screen.label),
                        _ => assert_eq!(titles.join(" and "), screen.label),
                    }
                    assert!(!OWN.contains(&screen.id), "{} is both", screen.id);
                }
                None => assert!(OWN.contains(&screen.id), "{} opens nothing", screen.id),
            }
        }
        for kind in KINDS {
            assert!(
                screens.iter().any(|screen| screen.id == kind.screen),
                "nothing opens {}",
                kind.screen
            );
        }
    }

    /// Who there is to ask about, as the real capability answers: every
    /// ServiceAccount, and the Users and Groups a binding names. What it
    /// could not list is part of the answer, and a list that dropped it
    /// would claim to be everyone.
    #[test]
    fn the_subjects_of_a_cluster_are_listed_with_what_could_not_be_read_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = fake_api(|asked| {
                let mut list = listed(asked);
                match asked.path.rsplit('/').next() {
                    // Not a list: the namespaced bindings cannot be read.
                    Some("rolebindings") => return json!({
                        "kind": "Status", "apiVersion": "v1", "status": "Failure",
                        "message": "rolebindings is forbidden", "reason": "Forbidden", "code": 403,
                    }),
                    Some("clusterrolebindings") => {
                        let rbac = "rbac.authorization.k8s.io";
                        list["items"][0]["subjects"] = json!([
                            { "kind": "User", "name": "alice", "apiGroup": rbac },
                            { "kind": "Group", "name": "alice", "apiGroup": rbac },
                        ]);
                    }
                    _ => {}
                }
                list
            });
            cache.preload("kind-demo", client).await;
            requests
        });

        let subjects = of("access").expect("the access explorer lists subjects");
        // Chosen namespaces are nothing to it: it is asked of the cluster.
        let listed = backend.wait(backend.list(subjects, "kind-demo", &["payments".into()]));
        let listed = listed.unwrap();
        let mut shown: Vec<Vec<String>> = listed
            .rows
            .iter()
            .map(|row| {
                subjects
                    .columns
                    .iter()
                    .map(|column| column.show(row).0)
                    .collect()
            })
            .collect();
        shown.sort();
        assert_eq!(
            shown,
            [
                ["alice", "Group", "—"],
                ["alice", "User", "—"],
                ["one", "ServiceAccount", "payments"],
            ]
        );
        assert_eq!(listed.gaps.len(), 1, "{:?}", listed.gaps);
        assert_eq!(listed.gaps[0].0, "the RoleBindings");
        assert!(!listed.gaps[0].1.is_empty());
        // No namespace in any path it read.
        let requests = requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .all(|seen| !seen.path.contains("/namespaces/")),
            "{requests:?}"
        );
        // It is a list of its own, outside the kinds that have manifests.
        assert!(KINDS.iter().all(|kind| kind.screen != "access"));
        assert_eq!((subjects.manifest, subjects.namespaced), (None, false));
    }

    /// A subject is an account of a namespace, or a user or a group of
    /// none: its pane says which, as a binding's says which kind it is.
    #[test]
    fn a_row_that_says_its_own_kind_is_about_a_thing_of_that_kind_where_it_lives() {
        let subjects = of("access").unwrap();
        let account = |namespace: &str| json!({ "kind": "ServiceAccount", "name": "default", "namespace": namespace });
        assert_eq!(
            subjects.about(&account("payments")),
            "ServiceAccount · payments"
        );
        assert_eq!(subjects.about(&account("batch")), "ServiceAccount · batch");
        let user = json!({ "kind": "User", "name": "alice", "namespace": null });
        assert_eq!(subjects.about(&user), "User");
        let binding = |kind: &str, namespace: &str| json!({ "kind": kind, "name": "edit", "namespace": namespace });
        assert_eq!(
            super::BINDINGS.about(&binding("RoleBinding", "payments")),
            "RoleBinding · payments"
        );
        assert_eq!(
            super::BINDINGS.about(&binding("ClusterRoleBinding", "")),
            "ClusterRoleBinding"
        );
        // A kind whose rows are all of one kind says that, and a
        // namespace only if it lives in one.
        assert_eq!(
            super::PERMISSIONS.about(&json!({ "name": "pods", "namespace": "payments" })),
            "Permission"
        );
        let node = json!({ "name": "node-1", "namespace": "payments", "kind": "Node" });
        assert_eq!(of("nodes").unwrap().about(&node), "Node");
    }

    /// A kind's name for a reader is not what the API calls it, and a kind
    /// the backend cannot place would be asked for in the wrong group, or
    /// in `default`, and nothing would say so. So: every kind, listed and
    /// then asked for through the real registry, and where the request went.
    #[test]
    fn a_manifest_is_asked_for_where_the_api_server_keeps_that_kind() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = fake_api(|asked| match asked.path.ends_with("/one") {
                true => {
                    json!({ "apiVersion": "v1", "kind": "Thing", "metadata": { "name": "one" } })
                }
                false => listed(asked),
            });
            cache.preload("kind-demo", client).await;
            requests
        });
        let core = "/api/v1/namespaces/payments";
        let group =
            |group: &str, plural: &str| format!("/apis/{group}/namespaces/payments/{plural}/one");
        let rbac = "rbac.authorization.k8s.io/v1";
        let expected: Vec<(&str, Option<String>)> = vec![
            ("node", Some("/api/v1/nodes/one".into())),
            ("namespace", Some("/api/v1/namespaces/one".into())),
            // Its row is named by a key of the list's, not by the object.
            ("event", None),
            ("pod", Some(format!("{core}/pods/one"))),
            ("deployment", Some(group("apps/v1", "deployments"))),
            ("StatefulSet", Some(group("apps/v1", "statefulsets"))),
            ("DaemonSet", Some(group("apps/v1", "daemonsets"))),
            ("job", Some(group("batch/v1", "jobs"))),
            ("CronJob", Some(group("batch/v1", "cronjobs"))),
            ("ConfigMap", Some(format!("{core}/configmaps/one"))),
            ("secret", Some(format!("{core}/secrets/one"))),
            ("service", Some(format!("{core}/services/one"))),
            ("ingress", Some(group("networking.k8s.io/v1", "ingresses"))),
            (
                "EndpointSlice",
                Some(group("discovery.k8s.io/v1", "endpointslices")),
            ),
            (
                "NetworkPolicy",
                Some(group("networking.k8s.io/v1", "networkpolicies")),
            ),
            (
                "PersistentVolumeClaim",
                Some(format!("{core}/persistentvolumeclaims/one")),
            ),
            (
                "PersistentVolume",
                Some("/api/v1/persistentvolumes/one".into()),
            ),
            (
                "StorageClass",
                Some("/apis/storage.k8s.io/v1/storageclasses/one".into()),
            ),
            (
                "ServiceAccount",
                Some(format!("{core}/serviceaccounts/one")),
            ),
            ("role", Some(group(rbac, "roles"))),
            ("RoleBinding", Some(group(rbac, "rolebindings"))),
            (
                "ClusterRole",
                Some(format!("/apis/{rbac}/clusterroles/one")),
            ),
            (
                "ClusterRoleBinding",
                Some(format!("/apis/{rbac}/clusterrolebindings/one")),
            ),
            // A release is Helm's, kept in a Secret: not a manifest to show.
            ("Helm release", None),
        ];
        assert_eq!(
            KINDS.iter().map(|kind| kind.one).collect::<Vec<_>>(),
            expected.iter().map(|(one, _)| *one).collect::<Vec<_>>()
        );
        for (kind, (one, path)) in KINDS.iter().zip(expected) {
            let listed = backend.wait(backend.list(kind, "kind-demo", &[]));
            let listed = listed.unwrap_or_else(|why| panic!("{one}: {why}"));
            let of = Of::row(kind, "kind-demo", "kind-demo", &listed.rows[0]);
            requests.lock().unwrap().clear();
            let went = of.map(|of| {
                let answer = backend.wait(backend.call::<Value>("k8s.getManifest", asks(&of)));
                assert!(answer.is_ok(), "{one}: {answer:?}");
                let seen = requests.lock().unwrap();
                let got = seen.iter().filter(|seen| seen.path.ends_with("/one"));
                got.map(|seen| seen.path.clone())
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            assert_eq!(went, path, "{one}");
        }
        // Problems are worked out, not kept.
        assert_eq!(super::PROBLEMS.manifest, None);
    }

    /// A kind that lives in a namespace is read from `default` when none
    /// is named: the wrong object, and nothing says so. A row that names
    /// none has no manifest to ask for.
    #[test]
    fn a_row_that_does_not_say_where_it_lives_has_no_manifest_to_ask_for() {
        let pods = of("pods").unwrap();
        let row = |namespace: &str, name: &str| json!({ "name": name, "namespace": namespace });
        let found = Of::row(pods, "asks", "demo", &row("payments", "web")).unwrap();
        assert_eq!(
            asks(&found),
            json!({ "context": "asks", "kind": "Pod", "namespace": "payments", "name": "web" })
        );
        assert_eq!(Of::row(pods, "asks", "demo", &row("", "web")), None);
        assert_eq!(Of::row(pods, "asks", "demo", &row("payments", "")), None);
        // One that lives in none is asked for without one, whatever its row says.
        let nodes = of("nodes").unwrap();
        let found = Of::row(nodes, "asks", "demo", &row("payments", "node-1")).unwrap();
        assert_eq!(
            asks(&found),
            json!({ "context": "asks", "kind": "Node", "name": "node-1" })
        );
    }

    /// One resource of any kind, as a stand-in API server lists it: the
    /// fields every kind has, and the ones some kinds cannot be read without.
    fn listed(asked: &Seen) -> Value {
        let path = asked.path.as_str();
        let mut item = json!({
            "metadata": {
                "name": "one", "namespace": "payments",
                "creationTimestamp": "2026-12-27T08:00:00Z",
                "labels": { "team": "payments" },
            },
            "roleRef": { "apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "view" },
            "involvedObject": { "kind": "Pod", "name": "one", "apiVersion": "v1" },
            "reason": "BackOff", "type": "Warning", "message": "Back-off restarting",
            "source": { "component": "kubelet" },
            "addressType": "IPv4",
            "endpoints": [],
            "provisioner": "example.test/disk",
        });
        if path.ends_with("/nodes") {
            item["status"] =
                json!({ "addresses": [{ "type": "InternalIP", "address": "10.0.0.7" }] });
        }
        let run = json!({ "template": { "spec": { "containers": [] } } });
        if path.ends_with("/jobs") {
            item["spec"] = run.clone();
        }
        if path.ends_with("/cronjobs") {
            item["spec"] = json!({ "schedule": "*/5 * * * *", "jobTemplate": { "spec": run } });
        }
        // Helm keeps a release in a Secret it labels as its own: the
        // release as JSON, in base64 twice (the Secret's, and Helm's):
        // {"name":"one","namespace":"payments","version":3,"info":{"status":"deployed","last_deployed":"2026-12-27T08:00:00Z"},"chart":{"metadata":{"name":"redis","version":"19.1.0","appVersion":"7.2.4"}}}
        if path.ends_with("/secrets") && asked.query.contains("owner%3Dhelm") {
            item["data"] = json!({ "release": "ZXlKdVlXMWxJam9pYjI1bElpd2libUZ0WlhOd1lXTmxJam9pY0dGNWJXVnVkSE1pTENKMlpYSnphVzl1SWpvekxDSnBibVp2SWpwN0luTjBZWFIxY3lJNkltUmxjR3h2ZVdWa0lpd2liR0Z6ZEY5a1pYQnNiM2xsWkNJNklqSXdNall0TVRJdE1qZFVNRGc2TURBNk1EQmFJbjBzSW1Ob1lYSjBJanA3SW0xbGRHRmtZWFJoSWpwN0ltNWhiV1VpT2lKeVpXUnBjeUlzSW5abGNuTnBiMjRpT2lJeE9TNHhMakFpTENKaGNIQldaWEp6YVc5dUlqb2lOeTR5TGpRaWZYMTk=" });
        }
        json!({ "apiVersion": "v1", "kind": "List", "metadata": {}, "items": [item] })
    }

    /// The desktop host's registry, whole, over a stand-in API server: what
    /// this table names is what that registry serves.
    #[test]
    fn every_column_is_a_field_the_real_capability_answers_with() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        let requests = backend.wait(async {
            let (client, requests) = fake_api(listed);
            cache.preload("kind-demo", client).await;
            requests
        });

        let mut undated = Vec::new();
        for kind in KINDS {
            let rows = backend
                .wait(backend.list(kind, "kind-demo", &[]))
                .unwrap_or_else(|error| panic!("{}: {error}", kind.screen))
                .rows;
            assert_eq!(rows.len(), 1, "{}", kind.screen);
            for column in kind.columns.iter().chain(kind.facts) {
                assert!(
                    rows[0].get(column.key).is_some(),
                    "{} has no {}: {}",
                    kind.screen,
                    column.key,
                    rows[0]
                );
                // An age is ordered by when the row was made, where the row
                // says so: as the cluster wrote it, which orders as text.
                if column.key == "age" && rows[0]["created"] != "2026-12-27T08:00:00Z" {
                    assert_eq!(rows[0].get("created"), None, "{}", kind.screen);
                    undated.push(kind.screen);
                }
            }
        }
        // These are ordered by the age they show alone.
        assert_eq!(undated, ["namespaces"]);
        // Every namespace of the cluster, or the cluster: never one namespace.
        let asked = requests.lock().unwrap();
        assert!(asked.len() >= KINDS.len());
        for request in asked.iter() {
            assert!(!request.path.contains("/namespaces/"), "{}", request.path);
        }
    }

    /// Each column's text for `row`, in order.
    fn shown(screen: &str, row: Value) -> Vec<String> {
        let kind = of(screen).unwrap_or_else(|| panic!("no kind for {screen}"));
        kind.columns.iter().map(|c| c.show(&row).0).collect()
    }

    /// What one column shows for `row`.
    fn cell(screen: &str, key: &str, row: Value) -> (String, Option<Tone>) {
        let kind = of(screen).unwrap_or_else(|| panic!("no kind for {screen}"));
        let column = kind.columns.iter().find(|c| c.key == key).unwrap();
        column.show(&row)
    }

    /// The names of `rows` in ascending order of one column. Rows alike in
    /// it stay in the order given.
    fn ordered(screen: &str, key: &str, mut rows: Vec<Value>) -> Vec<String> {
        let kind = of(screen).unwrap_or_else(|| panic!("no kind for {screen}"));
        let column = kind.columns.iter().find(|c| c.key == key).unwrap();
        rows.sort_by(|a, b| column.order(a).compare(&column.order(b)));
        rows.iter()
            .map(|row| row["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_number_orders_as_a_number_and_a_name_as_a_reader_counts() {
        let restarted = |name: &str, restarts: u64| json!({ "name": name, "restarts": restarts });
        assert_eq!(
            ordered(
                "pods",
                "restarts",
                vec![
                    restarted("ten", 10),
                    restarted("two", 2),
                    restarted("none", 0)
                ]
            ),
            ["none", "two", "ten"]
        );
        // A run of digits is the number it writes, and a capital is no
        // different from a small letter.
        let named = |name: &str| json!({ "name": name });
        assert_eq!(
            ordered(
                "pods",
                "name",
                vec![
                    named("cart"),
                    named("api-10"),
                    named("Api-2"),
                    named("api-1"),
                    named("api")
                ]
            ),
            ["api", "api-1", "Api-2", "api-10", "cart"]
        );
        let name = |name: &str| Order::Text(name.to_string());
        assert_eq!(name("API").compare(&name("api")), Ordering::Equal);
        assert_eq!(name("node-007").compare(&name("node-7")), Ordering::Equal);
    }

    #[test]
    fn a_row_with_nothing_in_a_column_orders_before_every_other() {
        assert_eq!(
            ordered(
                "pods",
                "namespace",
                vec![
                    json!({ "name": "placed", "namespace": "payments" }),
                    json!({ "name": "missing" }),
                    json!({ "name": "empty", "namespace": "" }),
                ]
            ),
            ["missing", "empty", "placed"]
        );
        // The dash a cell shows for nothing is not a word to order by.
        assert_eq!(
            ordered(
                "storageclasses",
                "default",
                vec![
                    json!({ "name": "fast", "default": true }),
                    json!({ "name": "slow", "default": false }),
                ]
            ),
            ["slow", "fast"]
        );
    }

    #[test]
    fn a_capacity_orders_by_its_size_and_not_by_how_it_is_written() {
        let sized = |name: &str, capacity: &str| json!({ "name": name, "capacity": capacity });
        for screen in ["persistentvolumes", "persistentvolumeclaims"] {
            assert_eq!(
                ordered(
                    screen,
                    "capacity",
                    vec![
                        sized("ten-gi", "10Gi"),
                        sized("half-gi", "500Mi"),
                        sized("unbound", ""),
                        sized("two-ti", "2Ti"),
                        sized("one-g", "1G"),
                    ]
                ),
                ["unbound", "half-gi", "one-g", "ten-gi", "two-ti"],
                "{screen}"
            );
        }
    }

    #[test]
    fn a_status_orders_by_the_word_it_shows() {
        let pod = |name: &str, phase: &str, word: &str, waiting: &str| json!({ "name": name, "phase": phase, "status": word, "waitingReason": waiting });
        assert_eq!(
            ordered(
                "pods",
                "status",
                vec![
                    pod("well", "Running", "Running", ""),
                    pod(
                        "crashing",
                        "Running",
                        "CrashLoopBackOff",
                        "CrashLoopBackOff"
                    ),
                    // No word of its own: the one worked out for it.
                    pod("starting", "Pending", "", "ContainerCreating"),
                ]
            ),
            ["starting", "crashing", "well"]
        );
    }

    #[test]
    fn an_age_orders_by_how_old_and_two_alike_by_when_they_were_made() {
        let aged = |name: &str, age: &str, created: &str| json!({ "name": name, "age": age, "created": created });
        // Across units: a year is more than 300 days (#236 of the current app).
        assert_eq!(
            ordered(
                "pods",
                "age",
                vec![
                    aged("a-year", "1y", "2025-11-01T08:00:00Z"),
                    aged("days", "300d", "2026-03-06T08:00:00Z"),
                    aged("hours", "47h", "2026-12-29T09:00:00Z"),
                    aged("two-days", "2d", "2026-12-29T08:00:00Z"),
                    aged("minutes", "10m", "2026-12-31T07:50:00Z"),
                ]
            ),
            ["minutes", "hours", "two-days", "days", "a-year"]
        );
        // Both say 3d: the one made earlier is the older.
        assert_eq!(
            ordered(
                "pods",
                "age",
                vec![
                    aged("earlier", "3d", "2026-12-28T08:00:00Z"),
                    aged("later", "3d", "2026-12-28T09:30:00Z"),
                ]
            ),
            ["later", "earlier"]
        );
        // A row that does not say when it was made is ordered by its age
        // alone, and one with no age is younger than any that has one.
        assert_eq!(
            ordered(
                "pods",
                "age",
                vec![
                    json!({ "name": "old", "age": "2h" }),
                    json!({ "name": "new", "age": "0s" }),
                    json!({ "name": "unknown", "age": "-" }),
                    json!({ "name": "none" }),
                ]
            ),
            ["unknown", "none", "new", "old"]
        );
    }

    #[test]
    fn a_compact_age_is_read_in_seconds() {
        // The cases of `age.test.ts` in the current app.
        let read: Vec<_> = ["45s", "3m", "2h", "300d", "1y"]
            .into_iter()
            .map(age_seconds)
            .collect();
        assert_eq!(read, [45, 180, 7_200, 300 * 86_400, 365 * 86_400]);
        for unknown in ["-", "", "5x", "y5", "3 m"] {
            assert_eq!(age_seconds(unknown), -1, "{unknown}");
        }
        assert_eq!(age_seconds(" 3m "), 180);
    }

    #[test]
    fn every_column_orders_the_list_but_the_ones_the_current_app_leaves_out() {
        let fixed: Vec<_> = KINDS
            .iter()
            .flat_map(|kind| {
                let unsorted = kind.columns.iter().filter(|column| !column.sorts());
                unsorted.map(move |column| (kind.screen, column.key))
            })
            .collect();
        assert_eq!(
            fixed,
            [
                ("nodes", "internalIp"),
                ("namespaces", "labels"),
                ("events", "message"),
                ("jobs", "completions"),
                ("jobs", "failed"),
                ("jobs", "duration"),
                ("jobs", "owner"),
                ("jobs", "schedule"),
                ("jobs", "suspended"),
                ("jobs", "active"),
                ("jobs", "lastSchedule"),
            ]
        );
    }

    #[test]
    fn a_cell_is_the_rows_field_as_text_and_a_dash_when_there_is_nothing_to_say() {
        assert_eq!(
            shown(
                "deployments",
                json!({ "name": "api", "namespace": "payments", "ready": "2/3",
                        "upToDate": 2, "available": 0, "age": "3d" }),
            ),
            ["api", "payments", "2/3", "2", "0", "3d"]
        );
        // A text that is empty, and a field the row does not have.
        assert_eq!(
            shown(
                "statefulsets",
                json!({ "name": "db", "namespace": "payments", "ready": "1/1",
                        "updated": 1, "service": "" }),
            ),
            ["db", "payments", "1/1", "1", "—", "—"]
        );
    }

    #[test]
    fn a_kind_says_what_a_row_is_and_where_it_lives() {
        let about = |screen: &str, row: Value| of(screen).unwrap().about(&row);
        assert_eq!(
            about(
                "pods",
                crate::fixtures::pod("payments", "api-1", "Running", "Running")
            ),
            "Pod · payments"
        );
        assert_eq!(
            about("statefulsets", json!({ "name": "db", "namespace": "data" })),
            "StatefulSet · data"
        );
        // One that lives in no namespace is in none, whatever its row says.
        assert_eq!(
            about("nodes", json!({ "name": "node-1", "namespace": "odd" })),
            "Node"
        );
    }

    #[test]
    fn a_kind_says_of_a_row_what_its_columns_show_and_then_what_the_table_has_no_room_for() {
        let says = |screen: &str, row: Value| of(screen).unwrap().says(&row);
        let mut row = crate::fixtures::pod("payments", "api-1", "Pending", "CrashLoopBackOff");
        row["podIp"] = json!("10.244.1.23");
        assert_eq!(
            says("pods", row),
            [
                ("Status", "CrashLoopBackOff".to_string()),
                ("Ready", "0/1".to_string()),
                ("Restarts", "7".to_string()),
                ("Age", "3d".to_string()),
                ("Node", "node-1".to_string()),
                ("Pod IP", "10.244.1.23".to_string()),
                ("Image", "acme/app:1".to_string()),
            ]
        );
        let node = json!({
            "name": "node-1", "status": "Ready", "roles": "worker", "internalIp": "10.0.0.7",
            "version": "v1.34.1", "age": "41d", "taints": 2,
        });
        assert_eq!(
            says("nodes", node).last(),
            Some(&("Taints", "2".to_string()))
        );
    }

    /// A secret's row says how many keys it has. Whatever else a row might
    /// one day carry, only what the kind declares is said.
    #[test]
    fn a_kind_says_nothing_of_a_row_that_it_does_not_declare() {
        let secret = json!({
            "name": "ledger-db", "namespace": "payments", "type": "Opaque", "keys": 2,
            "age": "9d", "data": { "password": "aHVudGVyMg==" },
        });
        let said = of("secrets").unwrap().says(&secret);
        assert_eq!(
            said,
            [
                ("Type", "Opaque".to_string()),
                ("Keys", "2".to_string()),
                ("Age", "9d".to_string()),
            ]
        );
    }

    use crate::fixtures::event;

    /// A Job as `k8s.listJobs` describes one.
    fn job(failed: i64, active: i64) -> Value {
        json!({
            "name": "cart-sync-29978885", "namespace": "checkout", "completions": "1/1",
            "active": active, "failed": failed, "duration": "7s", "owner": "cart-sync",
            "created": "2026-12-31T09:55:00Z", "age": "5m", "createdAt": "2026-12-31T09:55:00Z",
        })
    }

    /// A CronJob as `k8s.listCronJobs` describes one.
    fn cronjob(suspended: bool) -> Value {
        json!({
            "name": "cart-sync", "namespace": "checkout", "schedule": "*/5 * * * *",
            "suspended": suspended, "active": 0, "lastSchedule": "2m",
            "created": "2026-10-24T08:00:00Z", "age": "67d", "createdAt": "2026-10-24T08:00:00Z",
        })
    }

    #[test]
    fn a_job_is_a_row_of_how_far_it_got_and_who_started_it() {
        assert_eq!(
            shown("jobs", job(0, 0)),
            [
                "cart-sync-29978885",
                "checkout",
                "1/1",
                "Complete",
                "7s",
                "cart-sync",
                "5m"
            ]
        );
        assert_eq!(
            cell("jobs", "failed", job(2, 1)),
            ("Failed".to_string(), Some(Tone::Danger))
        );
        assert_eq!(
            cell("jobs", "failed", job(0, 1)),
            ("Active".to_string(), Some(Tone::Warning))
        );
        // One still running has no duration yet, and one nobody owns no owner.
        let mut alone = job(0, 1);
        alone["duration"] = json!("");
        alone["owner"] = json!("");
        assert_eq!(shown("jobs", alone)[4..6], ["—", "—"]);
        assert_eq!(of("jobs").unwrap().about(&job(0, 0)), "Job · checkout");
    }

    /// A stamp `seconds` before now, as Helm writes one.
    fn ago(seconds: u64) -> String {
        (Timestamp::now() - std::time::Duration::from_secs(seconds)).to_string()
    }

    /// A release as `k8s.listHelmReleases` describes one.
    fn release(status: &str, updated: &str) -> Value {
        json!({
            "name": "redis", "namespace": "cache", "revision": 3, "status": status,
            "chart": "redis", "chartVersion": "19.1.0", "appVersion": "7.2.4",
            "updated": updated,
        })
    }

    #[test]
    fn how_long_ago_is_told_from_a_stamp_in_either_form_helm_writes() {
        let now: Timestamp = "2026-12-31T12:00:00Z".parse().unwrap();
        assert_eq!(since("2026-12-31T09:30:00Z", now), Some(9000));
        assert_eq!(since("2026-12-31T09:29:59.500000001Z", now), Some(9000));
        // The same instant, said where the clock is two hours ahead.
        assert_eq!(
            since("2026-12-31T11:30:00.000000000+02:00", now),
            Some(9000)
        );
        // A clock that runs ahead of this one.
        assert_eq!(since("2026-12-31T12:00:05Z", now), Some(-5));
        assert_eq!(since("", now), None);
        assert_eq!(since("yesterday", now), None);
    }

    #[test]
    fn a_helm_release_is_a_row_of_its_chart_its_revision_helms_word_and_how_long_ago() {
        // Mid-way between two and three hours, so the word does not turn
        // while the test runs.
        assert_eq!(
            shown("helm", release("deployed", &ago(9000))),
            ["redis", "cache", "redis-19.1.0", "3", "deployed", "2h"]
        );
        let kind = of("helm").unwrap();
        assert_eq!(kind.columns[0].heading, "Release");
        let said = |row: &Value| kind.says(row);
        assert_eq!(
            said(&release("deployed", "")).last().unwrap(),
            &("App version", "7.2.4".to_string())
        );

        let status = |word: &str| cell("helm", "status", release(word, ""));
        assert_eq!(status("deployed"), ("deployed".to_string(), Some(Success)));
        assert_eq!(status("failed"), ("failed".to_string(), Some(Danger)));
        assert_eq!(
            status("pending-rollback"),
            ("pending-rollback".to_string(), Some(Warning))
        );
        assert_eq!(
            status("superseded"),
            ("superseded".to_string(), Some(Tone::Neutral))
        );
        assert_eq!(status(""), ("—".to_string(), None));

        // A chart is said with its version, alone without one, and not at
        // all when the release names none.
        let chart = |name: &str, version: &str| {
            let row = json!({ "chart": name, "chartVersion": version });
            cell("helm", "chart", row).0
        };
        assert_eq!(chart("redis", ""), "redis");
        assert_eq!(chart("", ""), "—");

        // A release that says no time, or one that is no time.
        let updated = |stamp: &str| cell("helm", "updated", release("deployed", stamp)).0;
        assert_eq!(updated(""), "—");
        assert_eq!(updated("yesterday"), "—");
        assert_eq!(updated(&ago(40)), "40s");
        assert_eq!(updated(&ago(3 * 86_400 + 3600)), "3d");
    }

    #[test]
    fn releases_are_ordered_by_when_they_were_updated_and_not_by_the_words_for_it() {
        let named = |name: &str, updated: String| json!({ "name": name, "updated": updated });
        let rows = vec![
            // "2h" is before "51m" as text and after it as time.
            named("two-hours", ago(9000)),
            named("minutes", ago(51 * 60 + 30)),
            named("unstamped", String::new()),
            named("days", ago(3 * 86_400 + 3600)),
            // Said the same as the one above, and updated after it.
            named("days-and-later", ago(3 * 86_400 + 1800)),
        ];
        assert_eq!(
            ordered("helm", "updated", rows),
            [
                "unstamped",
                "minutes",
                "two-hours",
                "days-and-later",
                "days"
            ]
        );

        // By the instant and not by the clock: one instant is one place in
        // the order however it is written and whenever it is asked.
        let kind = of("helm").unwrap();
        let column = kind.columns.iter().find(|c| c.key == "updated").unwrap();
        let order = |stamp: &str| column.order(&json!({ "updated": stamp }));
        let then = order("2026-12-01T08:00:00.5+02:00");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        assert!(then.compare(&order("2026-12-01T06:00:00Z")).is_eq());
        assert!(then.compare(&order("2026-12-01T06:00:01Z")).is_gt());
    }

    #[test]
    fn a_cronjob_is_a_row_of_its_schedule_and_whether_it_runs() {
        let cronjobs = on("jobs").nth(1).expect("the second kind of the screen");
        assert_eq!(cronjobs.title, "CronJobs");
        let shown = |row: &Value| -> Vec<String> {
            let cells = cronjobs.columns.iter().map(|column| column.show(row).0);
            cells.collect()
        };
        assert_eq!(
            shown(&cronjob(false)),
            [
                "cart-sync",
                "checkout",
                "*/5 * * * *",
                "Active",
                "0",
                "2m",
                "67d"
            ]
        );
        let state = &cronjobs.columns[3];
        assert_eq!(state.heading, "State");
        assert_eq!(
            state.show(&cronjob(true)),
            ("Suspended".to_string(), Some(Tone::Neutral))
        );
        // One that never ran.
        let mut new = cronjob(false);
        new["lastSchedule"] = json!("");
        assert_eq!(shown(&new)[5], "—");
        assert_eq!(cronjobs.about(&new), "CronJob · checkout");
    }

    #[test]
    fn a_screen_stands_for_one_kind_but_the_one_for_jobs_and_cronjobs() {
        let titles = |screen: &str| -> Vec<_> { on(screen).map(|kind| kind.title).collect() };
        assert_eq!(titles("jobs"), ["Jobs", "CronJobs"]);
        assert_eq!(of("jobs").unwrap().title, "Jobs");
        assert_eq!(titles("pods"), ["Pods"]);
        assert_eq!(titles("overview"), [""; 0]);
        // What a reader switches by is the capability, which no two share.
        let mut asked: Vec<_> = KINDS.iter().map(|kind| kind.capability).collect();
        asked.sort_unstable();
        asked.dedup();
        assert_eq!(asked.len(), KINDS.len());
    }

    /// The rules read a pod's, a node's and an event's fields by name, and a
    /// name the capability does not answer with reads as nothing: fewer
    /// problems, silently. So: the real registry, over a stand-in API server
    /// with one broken pod, one cordoned node under pressure and one warning
    /// a minute old.
    #[test]
    fn problems_are_worked_out_from_what_the_real_capabilities_answer() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        backend.wait(async {
            let (client, _) = fake_api(|asked| {
                let mut list = listed(asked);
                let item = &mut list["items"][0];
                match asked.path.rsplit('/').next() {
                    Some("pods") => {
                        item["spec"] =
                            json!({ "containers": [{ "name": "app", "image": "acme/app:1" }] });
                        item["status"] = json!({ "phase": "Running", "containerStatuses": [{
                            "name": "app", "image": "acme/app:1", "imageID": "", "ready": false,
                            "restartCount": 14,
                            "state": { "waiting": { "reason": "CrashLoopBackOff" } },
                        }] });
                    }
                    Some("nodes") => {
                        item["spec"] = json!({ "unschedulable": true, "taints": [{
                            "key": "node.kubernetes.io/memory-pressure", "effect": "NoSchedule",
                        }] });
                        item["status"]["conditions"] =
                            json!([{ "type": "Ready", "status": "True" }]);
                    }
                    Some("events") => {
                        let at = Timestamp::now() - std::time::Duration::from_secs(60);
                        item["involvedObject"] =
                            json!({ "kind": "Widget", "name": "api", "apiVersion": "acme.io/v1" });
                        item["reason"] = json!("ReconcileFailed");
                        item["count"] = json!(6);
                        item["lastTimestamp"] = json!(at.to_string());
                    }
                    _ => {}
                }
                list
            });
            cache.preload("kind-demo", client).await;
        });

        let listed = backend.wait(backend.list(&super::PROBLEMS, "kind-demo", &[]));
        let listed = listed.unwrap();
        assert_eq!(listed.gaps, []);
        let shown: Vec<Vec<String>> = listed
            .rows
            .iter()
            .map(|row| {
                super::PROBLEMS
                    .columns
                    .iter()
                    .map(|c| c.show(row).0)
                    .collect()
            })
            .collect();
        let age = |at: usize| shown[at][5].clone();
        assert_eq!(
            shown,
            [
                // No role and no version said: nothing, not "<none> · ".
                vec![
                    "Ready,SchedulingDisabled,MemoryPressure".to_string(),
                    "Critical".into(),
                    "Node one".into(),
                    "Cluster-scoped".into(),
                    "—".into(),
                    age(0),
                ],
                vec![
                    "CrashLoopBackOff".to_string(),
                    "Critical".into(),
                    "Pod one".into(),
                    "payments".into(),
                    "0/1 ready · 14 restarts".into(),
                    age(1),
                ],
                vec![
                    "ReconcileFailed".to_string(),
                    "Warning".into(),
                    "Widget api (acme.io)".into(),
                    "payments".into(),
                    "Back-off restarting · 6 occurrences".into(),
                    "1m".into(),
                ],
            ],
            "{:#?}",
            listed.rows
        );
    }

    /// Problems are a list no capability answers, so they are not a row of
    /// the table of kinds; a screen finds them as it finds any kind.
    #[test]
    fn problems_are_a_kind_of_their_own_worked_out_from_pods_nodes_and_events() {
        let problems = of("problems").expect("problems are a kind");
        let derived = problems
            .derived
            .as_ref()
            .expect("worked out from other lists");
        assert_eq!(derived.from, ["pods", "nodes", "events"]);
        for screen in derived.from {
            assert!(KINDS.iter().any(|kind| kind.screen == *screen), "{screen}");
        }
        assert!(KINDS.iter().all(|kind| kind.derived.is_none()));
        assert_eq!(on("problems").count(), 1);

        let headings: Vec<_> = problems.columns.iter().map(|c| c.heading).collect();
        assert_eq!(
            headings,
            [
                "Problem",
                "Severity",
                "Resource",
                "Namespace",
                "Details",
                "Age"
            ]
        );
        let row = |severity: &str, kind: &str, namespace: &str, object: &str, reason: &str| {
            json!({
                "name": format!("{kind}/{object}"), "namespace": namespace, "severity": severity,
                "kind": kind, "group": "", "object": object, "reason": reason,
                "detail": "0/1 ready · 14 restarts", "age": "3m",
                "created": "2026-12-27T08:00:00Z",
            })
        };
        let shown =
            |row: &Value| -> Vec<_> { problems.columns.iter().map(|c| c.show(row)).collect() };
        let said = |text: &str| (text.to_string(), None);
        // The reason in the tone of how bad it is, which the next column
        // says in a word.
        let crash = row("critical", "Pod", "checkout", "web", "CrashLoopBackOff");
        assert_eq!(
            shown(&crash),
            [
                ("CrashLoopBackOff".to_string(), Some(Tone::Danger)),
                said("Critical"),
                said("Pod web"),
                said("checkout"),
                said("0/1 ready · 14 restarts"),
                said("3m"),
            ]
        );
        let cordoned = row("warning", "Node", "", "worker", "Ready,SchedulingDisabled");
        assert_eq!(
            shown(&cordoned)[..4],
            [
                ("Ready,SchedulingDisabled".to_string(), Some(Tone::Warning)),
                said("Warning"),
                said("Node worker"),
                // A node lives in no namespace, and says so.
                said("Cluster-scoped"),
            ]
        );
        let odd = row("unknown", "Pod", "checkout", "web", "BrandNewState");
        assert_eq!(
            shown(&odd)[..2],
            [
                ("BrandNewState".to_string(), Some(Tone::Neutral)),
                said("Unknown")
            ]
        );
        let earlier = row("past", "Pod", "checkout", "web", "BackOff");
        assert_eq!(
            shown(&earlier)[..2],
            [
                ("BackOff".to_string(), Some(Tone::Neutral)),
                said("Earlier")
            ]
        );
        // A kind that is not Kubernetes' own says whose it is.
        let mut custom = row(
            "warning",
            "Deployment",
            "checkout",
            "api",
            "ReconcileFailed",
        );
        custom["group"] = json!("acme.io");
        assert_eq!(shown(&custom)[2], said("Deployment api (acme.io)"));

        // Beside the list: the problem, what it is about and where, the
        // detail whole, and the warnings on a row of its own.
        assert_eq!(problems.name(&crash), "CrashLoopBackOff");
        assert_eq!(problems.about(&crash), "Pod · checkout");
        assert_eq!(problems.about(&cordoned), "Node");
        assert_eq!(
            problems.note(&crash).as_deref(),
            Some("0/1 ready · 14 restarts")
        );
        let mut warned = crash.clone();
        warned["warning"] = json!("BackOff + 1 other warning");
        warned["count"] = json!(6);
        assert_eq!(
            problems.says(&warned),
            [
                ("Severity", "Critical".to_string()),
                ("Resource", "Pod web".to_string()),
                ("Age", "3m".to_string()),
                ("Warnings", "BackOff + 1 other warning".to_string()),
            ]
        );
        assert_eq!(problems.says(&crash)[3].1, "—");
        // How often the warnings were given is said with the details, as
        // the current app says it, and not at all of one given once.
        assert_eq!(
            problems.note(&warned).as_deref(),
            Some("0/1 ready · 14 restarts · 6 occurrences")
        );
        let mut once = warned.clone();
        once["count"] = json!(1);
        assert_eq!(
            problems.note(&once).as_deref(),
            Some("0/1 ready · 14 restarts")
        );
        let mut bare = warned.clone();
        bare["detail"] = json!("");
        assert_eq!(shown(&bare)[4], said("— · 6 occurrences"));
        // The severity has no order of its own to give: worst first is how
        // the list starts.
        let sorts: Vec<_> = problems.columns.iter().map(|c| c.sorts()).collect();
        assert_eq!(sorts, [true, false, true, true, false, true]);
    }

    #[test]
    fn an_event_is_a_row_of_its_reason_and_what_it_is_about_with_a_warning_toned() {
        let warning = event("BackOff", "Warning", "20s", "2026-12-31T10:00:00Z");
        assert_eq!(
            shown("events", warning.clone()),
            [
                "BackOff",
                "Warning",
                "Pod/ledger-worker-7f88",
                "payments",
                "Back-off restarting failed container ledger-worker",
                "14",
                "20s",
            ]
        );
        assert_eq!(
            cell("events", "type", warning),
            ("Warning".to_string(), Some(Tone::Warning))
        );
        let normal = event("Pulled", "Normal", "5m", "2026-12-31T09:55:00Z");
        assert_eq!(
            cell("events", "type", normal),
            ("Normal".to_string(), Some(Tone::Neutral))
        );
        // A cluster that sent no type still gets something to read.
        let untyped = event("Pulled", "", "5m", "2026-12-31T09:55:00Z");
        assert_eq!(cell("events", "type", untyped), ("—".to_string(), None));
    }

    #[test]
    fn a_row_is_called_by_what_its_first_column_shows() {
        let backoff = event("BackOff", "Warning", "20s", "2026-12-31T10:00:00Z");
        let events = of("events").unwrap();
        assert_eq!(events.name(&backoff), "BackOff");
        assert_eq!(events.about(&backoff), "Event · payments");
        // And is not said again under it, nor is its namespace, nor the
        // sentence a reader is given whole.
        assert_eq!(
            events.note(&backoff).as_deref(),
            Some("Back-off restarting failed container ledger-worker")
        );
        let mut silent = backoff.clone();
        silent["message"] = json!("");
        assert_eq!(events.note(&silent), None);
        assert_eq!(
            events.says(&backoff),
            [
                ("Type", "Warning".to_string()),
                ("Object", "Pod/ledger-worker-7f88".to_string()),
                ("Count", "14".to_string()),
                ("Last seen", "20s".to_string()),
                ("Source", "kubelet".to_string()),
                ("First seen", "38m".to_string()),
            ]
        );
        let api = crate::fixtures::pod("payments", "api-1", "Running", "Running");
        assert_eq!(of("pods").unwrap().name(&api), "api-1");
        assert_eq!(of("pods").unwrap().note(&api), None);
    }

    #[test]
    fn an_events_message_takes_the_room_the_others_leave_and_a_name_does_elsewhere() {
        let events = of("events").unwrap();
        assert_eq!(events.columns[events.filling()].key, "message");
        for kind in KINDS.iter().filter(|kind| kind.screen != "events") {
            assert_eq!(kind.filling(), 0, "{}", kind.screen);
        }
    }

    /// The cluster sends events in no order a reader wants.
    #[test]
    fn events_start_newest_first_and_every_other_kind_as_the_cluster_sent_it() {
        let reasons = |rows: &[Value], key: &str| -> Vec<String> {
            rows.iter()
                .map(|row| super::text(row, key).to_string())
                .collect()
        };
        let mut events = vec![
            event("Pulled", "Normal", "5m", "2026-12-31T09:55:00Z"),
            event("Scheduled", "Normal", "38m", "2026-12-31T09:22:00Z"),
            event("BackOff", "Warning", "20s", "2026-12-31T09:59:40Z"),
            // As old as another by what it shows, and seen later.
            event("Started", "Normal", "5m", "2026-12-31T09:55:20Z"),
        ];
        of("events").unwrap().arrange(&mut events);
        assert_eq!(
            reasons(&events, "reason"),
            ["BackOff", "Started", "Pulled", "Scheduled"]
        );

        let pod = |name: &str, age: &str| {
            let mut pod = crate::fixtures::pod("payments", name, "Running", "Running");
            pod["age"] = json!(age);
            pod
        };
        let mut pods = vec![pod("old", "9d"), pod("new", "1m"), pod("middle", "3h")];
        of("pods").unwrap().arrange(&mut pods);
        assert_eq!(reasons(&pods, "name"), ["old", "new", "middle"]);
    }

    #[test]
    fn a_pod_is_a_row_of_what_kubectl_would_say_about_it() {
        let pod = |phase: &str, word: &str, waiting: &str| {
            json!({ "name": "api-7d9", "namespace": "payments", "phase": phase, "status": word,
                    "waitingReason": waiting, "ready": "0/1", "restarts": 7, "age": "3d" })
        };
        assert_eq!(
            shown(
                "pods",
                pod("Running", "CrashLoopBackOff", "CrashLoopBackOff")
            ),
            ["api-7d9", "payments", "CrashLoopBackOff", "0/1", "7", "3d"]
        );
        let status = |phase: &str, word: &str, waiting: &str| {
            cell("pods", "status", pod(phase, word, waiting))
        };
        assert_eq!(
            status("Running", "Running", ""),
            ("Running".into(), Some(Success))
        );
        assert_eq!(
            status("Running", "CrashLoopBackOff", "CrashLoopBackOff"),
            ("CrashLoopBackOff".into(), Some(Danger))
        );
        // A row from a backend that sends no kubectl word: the word is
        // worked out as the current app does.
        assert_eq!(
            status("Pending", "", "ContainerCreating"),
            ("ContainerCreating".into(), Some(Warning))
        );
    }

    #[test]
    fn an_ingress_with_no_host_answers_for_every_host() {
        assert_eq!(cell("ingresses", "hosts", json!({ "hosts": "" })).0, "*");
        assert_eq!(
            cell(
                "ingresses",
                "hosts",
                json!({ "hosts": "shop.example.test" })
            )
            .0,
            "shop.example.test"
        );
    }

    #[test]
    fn a_volumes_capacity_is_sized_and_its_binding_toned() {
        let claim = |status: &str| {
            cell(
                "persistentvolumeclaims",
                "status",
                json!({ "status": status }),
            )
        };
        assert_eq!(claim("Bound"), ("Bound".into(), Some(Success)));
        assert_eq!(claim("Pending"), ("Pending".into(), Some(Warning)));
        assert_eq!(claim("Lost"), ("Lost".into(), Some(Tone::Neutral)));
        assert_eq!(
            cell(
                "persistentvolumeclaims",
                "capacity",
                json!({ "capacity": "536870912" })
            )
            .0,
            "512Mi"
        );

        let volume =
            |status: &str| cell("persistentvolumes", "status", json!({ "status": status }));
        for free_or_bound in ["Bound", "Available"] {
            assert_eq!(volume(free_or_bound), (free_or_bound.into(), Some(Success)));
        }
        assert_eq!(volume("Failed"), ("Failed".into(), Some(Danger)));
        assert_eq!(volume("Released"), ("Released".into(), Some(Tone::Neutral)));
        assert_eq!(
            cell("persistentvolumes", "capacity", json!({ "capacity": "" })).0,
            "—"
        );
    }

    #[test]
    fn the_default_storage_class_says_so_and_the_others_say_nothing() {
        let default = |is: bool| cell("storageclasses", "default", json!({ "default": is }));
        assert_eq!(default(true), ("Default".into(), Some(Success)));
        assert_eq!(default(false), ("—".into(), None));
    }

    #[test]
    fn a_node_is_read_by_its_readiness_and_its_cordon() {
        let node = |status: &str, cordoned: bool| {
            cell(
                "nodes",
                "status",
                json!({ "status": status, "unschedulable": cordoned }),
            )
        };
        assert_eq!(node("Ready", false), ("Ready".into(), Some(Success)));
        assert_eq!(
            node("Ready", true),
            ("Ready,SchedulingDisabled".into(), Some(Warning))
        );
        assert_eq!(node("NotReady", false), ("NotReady".into(), Some(Danger)));
        // A node with no address of its kind.
        assert_eq!(cell("nodes", "internalIp", json!({})).0, "—");
    }

    #[test]
    fn a_namespace_shows_its_phase_and_the_labels_somebody_gave_it() {
        let phase = |phase: &str| cell("namespaces", "phase", json!({ "phase": phase }));
        assert_eq!(phase("Active"), ("Active".into(), Some(Success)));
        assert_eq!(phase("Terminating"), ("Terminating".into(), Some(Warning)));

        let labels = |labels: Value| cell("namespaces", "labels", json!({ "labels": labels })).0;
        // The label every namespace is given by the cluster is not news.
        assert_eq!(
            labels(
                json!({ "team": "payments", "kubernetes.io/metadata.name": "payments",
                           "env": "prod" })
            ),
            "env=prod, team=payments"
        );
        assert_eq!(
            labels(json!({ "kubernetes.io/metadata.name": "default" })),
            "—"
        );
    }

    #[test]
    fn a_storage_quantity_is_said_in_the_nearest_binary_unit() {
        // `formatStorageSize`'s own cases (`storage.test.ts`).
        for (quantity, said) in [
            ("7586630231655", "6.9Ti"),
            ("1073741824", "1Gi"),
            ("536870912", "512Mi"),
            ("10Gi", "10Gi"),
            ("500Mi", "500Mi"),
            ("5G", "4.7Gi"),
            ("512", "512"),
            ("", "—"),
            ("nonsense", "nonsense"),
        ] {
            assert_eq!(storage_size(quantity), said, "{quantity}");
        }
    }
}
