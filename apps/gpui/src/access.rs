//! What one subject is granted: the access explorer's first question.
//!
//! It is read with `k8s.subjectAccess`, which answers with the bindings
//! that name the subject (or a group it is in), the permissions those add
//! up to, and what it could not list. This is what RBAC bindings grant and
//! no more: another authorizer can allow what no binding does.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::tab::TabBar;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, Context, Entity, EventEmitter, Window};
use serde_json::{json, Value};

use crate::backend::{gaps, Backend, Listed};
use crate::components::{GoTo, StateLine, Went};
use crate::kinds::{BINDINGS, PERMISSIONS};
use crate::manifest::Back;
use crate::resources::{Reload, ResourceList};

/// What one subject is granted, in place of the list it was picked in.
pub struct Access {
    subject: Subject,
    /// How many times it was read: an answer to an earlier read is late.
    asked: usize,
    /// The permissions, then the bindings: two lists of one answer. Each
    /// is given its rows here, and asks here to be read again.
    lists: [Entity<ResourceList>; 2],
    /// Which of the two is shown.
    shows: usize,
    /// The design's subject picker: the other subjects there are to ask
    /// about, by what each is called in it.
    picker: Entity<GoTo>,
    others: Vec<Subject>,
}

impl EventEmitter<Back> for Access {}
/// Another subject, chosen from this one's page.
impl EventEmitter<Subject> for Access {}

impl Access {
    pub fn new(subject: Subject, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lists = [&PERMISSIONS, &BINDINGS].map(|kind| {
            let (cluster, asks) = (subject.cluster.clone(), subject.asks.clone());
            let list = cx.new(|cx| ResourceList::new(kind, cluster, asks, &[], window, cx).fed());
            cx.subscribe(&list, |this, _, _: &Reload, cx| this.load(cx))
                .detach();
            list
        });
        let picker = cx.new(|cx| {
            GoTo::new(window, cx).called(
                "access-subject",
                "Subject",
                "Another subject",
                "Search users, groups and service accounts",
            )
        });
        cx.subscribe(&picker, |this, _, went: &Went, cx| {
            let chosen = this.others.iter().find(|other| other.label() == went.0);
            if let Some(chosen) = chosen.cloned() {
                cx.emit(chosen);
            }
        })
        .detach();
        Self {
            subject,
            asked: 0,
            lists,
            shows: 0,
            picker,
            others: Vec::new(),
        }
    }

    /// The subjects a reader can go on to from here.
    pub fn among(&mut self, others: Vec<Subject>, window: &mut Window, cx: &mut Context<Self>) {
        let names = others.iter().map(Subject::label).collect();
        self.others = others;
        self.picker
            .update(cx, |picker, cx| picker.offer(names, window, cx));
    }

    /// Read what the subject is granted, as an answer to this time of
    /// asking. One read is both lists'.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        let asked = self.asked;
        for list in &self.lists {
            list.update(cx, |list, cx| list.reading(cx));
        }
        let answer = cx
            .global::<Backend>()
            .call::<Value>("k8s.subjectAccess", asks(&self.subject));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            // The reader may have gone back meanwhile.
            this.update(cx, |this, cx| this.arrived(asked, answer, cx))
                .ok();
        })
        .detach();
    }

    /// Put the keyboard on the list shown.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.lists[self.shows].update(cx, |list, cx| list.focus(window, cx));
    }

    /// The answer to the read numbered `asked`. One of an earlier time is
    /// late: the reader asked again since.
    fn arrived(&mut self, asked: usize, read: Result<Value, String>, cx: &mut Context<Self>) {
        if asked != self.asked {
            return;
        }
        let rows: [fn(&Value) -> Vec<Value>; 2] = [permissions, bindings];
        for (list, rows) in self.lists.iter().zip(rows) {
            // What the answer could not list is missing from both.
            let listed = read.as_ref().map_err(String::clone).map(|answer| Listed {
                rows: rows(answer),
                gaps: gaps(answer),
                ..Listed::default()
            });
            list.update(cx, |list, cx| list.loaded(listed, cx));
        }
    }
}

impl Render for Access {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Subject {
            cluster,
            kind,
            namespace,
            name,
            ..
        } = &self.subject;
        let of = match namespace.is_empty() {
            true => format!("{kind} · {cluster}"),
            false => format!("{kind} · {namespace} · {cluster}"),
        };
        let shows = TabBar::new("access-lists")
            .segmented()
            .children(["Permissions", "Bindings"])
            .selected_index(self.shows)
            .on_click(cx.listener(|this, to: &usize, window, cx| {
                this.shows = (*to).min(1);
                // The list the keyboard was on is gone.
                this.focus(window, cx);
                cx.notify();
            }));
        let head = h_flex()
            .flex_none()
            .min_h(px(32.))
            .mx_5()
            .mt_4()
            .gap_3()
            .child(
                Button::new("access-back")
                    .outline()
                    .label("Back")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Back))),
            )
            // The name gives way before the controls do, and is cut.
            .child(
                div()
                    .id("access-name")
                    .test_support()
                    .aria_label(name.clone())
                    .min_w_0()
                    .child(
                        Label::new(name.clone())
                            .text_xl()
                            .line_height(px(28.))
                            .font_semibold()
                            .truncate(),
                    ),
            )
            .child(StateLine::new("access-of", of).one_line())
            .child(div().flex_1())
            // The design's subject picker, where there is another to go to.
            // It gives way before the name does.
            .children((!self.others.is_empty()).then(|| {
                div()
                    .w(px(240.))
                    .min_w(px(120.))
                    .flex_shrink(8.)
                    .child(self.picker.clone())
            }))
            .child(
                h_flex()
                    .id("access-shows")
                    .test_support()
                    .flex_none()
                    .child(shows),
            );
        // What the answer is, and what it is not: the cluster may allow
        // what no binding grants, and it knows less of some subjects.
        let mut covers = String::from(
            "What RBAC bindings grant. A cloud IAM, a webhook or another authorizer can allow more.",
        );
        covers.push_str(match kind.as_str() {
            "User" => " Only the user's own name and the groups Kubernetes adds itself were looked for: the cluster does not know which other groups a user is in, and what those are granted is not shown.",
            "Group" => " A member also holds what their own name and their other groups are granted.",
            _ => "",
        });
        v_flex()
            .size_full()
            .min_h_0()
            .child(head)
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pt_3()
                    .child(StateLine::new("access-note", covers)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.lists[self.shows].clone()),
            )
    }
}

/// Who is asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    /// What the cluster is asked by.
    pub asks: String,
    /// What a reader calls the cluster.
    pub cluster: String,
    /// "ServiceAccount", "User" or "Group".
    pub kind: String,
    /// A ServiceAccount's. Empty for a User or a Group, which are in none.
    pub namespace: String,
    pub name: String,
}

impl Subject {
    /// What tells it from every other subject: its kind, and where an
    /// account is.
    pub fn label(&self) -> String {
        let Self {
            kind,
            namespace,
            name,
            ..
        } = self;
        match namespace.is_empty() {
            // The name first: a narrow list cuts a line at its end.
            true => format!("{name} · {kind}"),
            false => format!("{namespace}/{name} · {kind}"),
        }
    }

    /// The subject a row of the subjects list names, if it names one that
    /// can be asked about.
    pub fn row(asks: &str, cluster: &str, row: &Value) -> Option<Self> {
        let said = |key: &str| Some(text(row, key)).filter(|said| !said.is_empty());
        let kind = said("kind")?;
        let namespace = match kind {
            // Asked about with no namespace, it would be answered as an
            // account nobody binds: an answer about nobody.
            "ServiceAccount" => said("namespace")?,
            "User" | "Group" => "",
            _ => return None,
        };
        Some(Self {
            asks: asks.into(),
            cluster: cluster.into(),
            kind: kind.into(),
            namespace: namespace.into(),
            name: said("name")?.into(),
        })
    }
}

/// What `k8s.subjectAccess` is asked.
pub fn asks(subject: &Subject) -> Value {
    let mut asks = json!({ "context": subject.asks, "kind": subject.kind, "name": subject.name });
    if !subject.namespace.is_empty() {
        asks["namespace"] = json!(subject.namespace);
    }
    asks
}

fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn each<'a>(of: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    of.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// Where a permission holds or a binding grants.
fn scope(of: &Value) -> &str {
    match text(of, "namespace") {
        "" => "Whole cluster",
        namespace => namespace,
    }
}

/// The verbs the design's matrix gives a column each: the ones a reader
/// looks for first. Any other is named in a column of its own.
pub const MATRIX: [&str; 6] = ["get", "list", "watch", "create", "update", "delete"];

/// A resource as kubectl names it: `pods/exec`, `leases.coordination.k8s.io`,
/// `deployments.apps/scale`.
fn resource_name(group: &str, resource: &str) -> String {
    let (plural, sub) = resource.split_once('/').unwrap_or((resource, ""));
    // Every resource of the core group, which has no name to say, is not
    // every resource.
    if group.is_empty() && plural == "*" {
        return format!("{resource} (core)");
    }
    let dot = if group.is_empty() { "" } else { "." };
    let slash = if sub.is_empty() { "" } else { "/" };
    format!("{plural}{dot}{group}{slash}{sub}")
}

/// The permissions of an answer, each as a row of [`crate::kinds::PERMISSIONS`].
pub fn permissions(answer: &Value) -> Vec<Value> {
    let grants: Vec<&Value> = each(answer, "grants").collect();
    let row = |permission: &Value| {
        let names: Vec<&str> = each(permission, "resourceNames")
            .filter_map(Value::as_str)
            .collect();
        let verbs: Vec<&str> = each(permission, "verbs")
            .map(|verb| text(verb, "verb"))
            .collect();
        // Each binding with the verbs it is one to grant, in the answer's
        // order of bindings.
        let mut by: std::collections::BTreeMap<u64, Vec<&str>> = Default::default();
        for verb in each(permission, "verbs") {
            for grant in each(verb, "grants").filter_map(Value::as_u64) {
                by.entry(grant).or_default().push(text(verb, "verb"));
            }
        }
        let via = by.iter().filter_map(|(at, verbs)| {
            let grant = grants.get(usize::try_from(*at).ok()?)?;
            let said = |key: &str| text(grant, key);
            let (binding, role) = (said("kind"), said("roleKind"));
            let (name, of) = (said("name"), said("roleName"));
            Some(format!(
                "{binding} {name}, {role} {of}: {}",
                verbs.join(", ")
            ))
        });
        let via: Vec<String> = via.collect();
        // The roles that grant it, once each, in the order of their bindings.
        let mut roles: Vec<String> = Vec::new();
        for grant in by
            .keys()
            .filter_map(|at| grants.get(usize::try_from(*at).ok()?))
        {
            let role = format!("{} {}", text(grant, "roleKind"), text(grant, "roleName"));
            if !roles.contains(&role) {
                roles.push(role);
            }
        }
        // "*" is every verb: each of the matrix's, and whatever else there is.
        let every = verbs.contains(&"*");
        // Said only where allowed: a cell with nothing to say is not.
        let mark = |verb: &'static str| (every || verbs.contains(&verb)).then_some(verb);
        let other: Vec<&str> = verbs
            .iter()
            .filter(|verb| !MATRIX.contains(verb))
            .copied()
            .collect();
        let (url, group, resource) = (
            text(permission, "url"),
            text(permission, "group"),
            text(permission, "resource"),
        );
        let place = text(permission, "namespace");
        json!({
            // What tells it from every other row: a resource is named again
            // for another place, and again for a few objects of it.
            "key": format!("{place}\n{group}\n{resource}\n{url}\n{}", names.join("\n")),
            // As the role writes it, a wildcard too. A URL is said to be
            // one, or a rule for every URL reads as one for every resource.
            "name": match url {
                "" => resource_name(group, resource),
                url => format!("URL {url}"),
            },
            "get": mark("get"), "list": mark("list"), "watch": mark("watch"),
            "create": mark("create"), "update": mark("update"), "delete": mark("delete"),
            "other": other.join(", "),
            "scope": scope(permission),
            "names": names.join(", "),
            "by": roles.join(", "),
            "via": via.join("; "),
        })
    };
    each(answer, "permissions").map(row).collect()
}

/// The bindings of an answer, each as a row of [`crate::kinds::BINDINGS`].
pub fn bindings(answer: &Value) -> Vec<Value> {
    let row = |grant: &Value| {
        let through = each(grant, "matched").map(|subject| {
            let (kind, name) = (text(subject, "kind"), text(subject, "name"));
            match text(subject, "namespace") {
                "" => format!("{kind} {name}"),
                namespace => format!("{kind} {namespace}/{name}"),
            }
        });
        let through: Vec<String> = through.collect();
        json!({
            "kind": text(grant, "kind"),
            "name": text(grant, "name"),
            "namespace": text(grant, "namespace"),
            "scope": scope(grant),
            "role": format!("{} {}", text(grant, "roleKind"), text(grant, "roleName")),
            "roleState": text(grant, "roleState"),
            "through": through.join(", "),
        })
    };
    each(answer, "grants").map(row).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::test_support::fake_api;

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use gpui_kit::test::{TestEventExt, TestQueryExt, TestWindowExt};
    use gpui_kit::{
        px, size, App, Entity, MouseButton, Role, TestAppContext, Window, WindowHandle,
    };

    use super::{asks, bindings, permissions, Access, Subject};
    use crate::backend::Backend;
    use crate::fixtures::backend_answering;
    use crate::kinds::{self, Kind, BINDINGS, PERMISSIONS};

    fn subject(kind: &str, namespace: &str, name: &str) -> Subject {
        Subject {
            asks: "kind-demo".into(),
            cluster: "demo".into(),
            kind: kind.into(),
            namespace: namespace.into(),
            name: name.into(),
        }
    }

    /// A ServiceAccount with no namespace is nobody: asked about, it would
    /// be answered as if it had no bindings, and that is not known.
    #[test]
    fn a_subject_is_asked_about_as_its_row_names_it_or_not_at_all() {
        let row = |row: Value| Subject::row("kind-demo", "demo", &row);
        let account =
            json!({ "kind": "ServiceAccount", "name": "builder", "namespace": "payments" });
        assert_eq!(
            row(account),
            Some(subject("ServiceAccount", "payments", "builder"))
        );
        let user = json!({ "kind": "User", "name": "alice", "namespace": null });
        assert_eq!(row(user), Some(subject("User", "", "alice")));
        // A User or a Group is in no namespace, whatever a row says.
        let group = json!({ "kind": "Group", "name": "devs", "namespace": "payments" });
        assert_eq!(row(group), Some(subject("Group", "", "devs")));

        assert_eq!(
            row(json!({ "kind": "ServiceAccount", "name": "builder" })),
            None
        );
        assert_eq!(
            row(json!({ "kind": "ServiceAccount", "name": "builder", "namespace": "" })),
            None
        );
        assert_eq!(row(json!({ "kind": "User", "name": "" })), None);
        assert_eq!(
            row(json!({ "kind": "Pod", "name": "web", "namespace": "payments" })),
            None
        );
        assert_eq!(row(json!({ "name": "alice" })), None);

        assert_eq!(
            asks(&subject("ServiceAccount", "payments", "builder")),
            json!({ "context": "kind-demo", "kind": "ServiceAccount", "name": "builder", "namespace": "payments" })
        );
        assert_eq!(
            asks(&subject("User", "", "alice")),
            json!({ "context": "kind-demo", "kind": "User", "name": "alice" })
        );
    }

    /// What `kind` shows of `rows`: each row's columns, then its facts.
    fn shown(kind: &Kind, rows: &[Value]) -> Vec<Vec<String>> {
        let says = |row: &Value| {
            let all = kind.columns.iter().chain(kind.facts);
            all.map(|column| column.show(row).0).collect()
        };
        rows.iter().map(says).collect()
    }

    /// The whole way, through the desktop host's registry over a stand-in
    /// API server: a row of the subjects list, asked about as it is named,
    /// reaches the bindings that name it, and each verb says the binding
    /// that really grants it.
    #[test]
    fn a_listed_subject_is_answered_with_its_own_bindings_and_what_each_grants() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        backend.wait(async {
            let rbac = "rbac.authorization.k8s.io";
            let (client, _) = fake_api(move |asked| {
                let named = |name: &str, namespace: Option<&str>| {
                    json!({ "name": name, "namespace": namespace, "creationTimestamp": "2026-12-27T08:00:00Z" })
                };
                let account = json!({ "kind": "ServiceAccount", "name": "builder", "namespace": "payments" });
                let items = match asked.path.rsplit('/').next() {
                    Some("serviceaccounts") => json!([{ "metadata": named("builder", Some("payments")) }]),
                    Some("clusterrolebindings") => json!([
                        {
                            "metadata": named("view-all", None),
                            "roleRef": { "apiGroup": rbac, "kind": "ClusterRole", "name": "view" },
                            "subjects": [account],
                        },
                        {
                            "metadata": named("ghost", None),
                            "roleRef": { "apiGroup": rbac, "kind": "ClusterRole", "name": "gone" },
                            "subjects": [{ "kind": "User", "name": "alice", "apiGroup": rbac }],
                        },
                    ]),
                    Some("rolebindings") => json!([{
                        "metadata": named("edit-here", Some("payments")),
                        "roleRef": { "apiGroup": rbac, "kind": "Role", "name": "editor" },
                        "subjects": [account, { "kind": "Group", "name": "devs", "apiGroup": rbac }],
                    }]),
                    Some("clusterroles") => json!([{
                        "metadata": named("view", None),
                        "rules": [
                            { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
                            { "nonResourceURLs": ["/metrics"], "verbs": ["get"] },
                        ],
                    }]),
                    Some("roles") => json!([{
                        "metadata": named("editor", Some("payments")),
                        "rules": [{
                            "apiGroups": ["apps"], "resources": ["deployments"],
                            "resourceNames": ["api", "web"], "verbs": ["get", "update"],
                        }],
                    }]),
                    _ => json!([]),
                };
                json!({ "apiVersion": "v1", "kind": "List", "metadata": {}, "items": items })
            });
            cache.preload("kind-demo", client).await;
        });

        let subjects = kinds::of("access").unwrap();
        let listed = backend
            .wait(backend.list(subjects, "kind-demo", &[]))
            .unwrap();
        assert!(listed.gaps.is_empty(), "{:?}", listed.gaps);
        let answer_for = |name: &str| {
            let row = listed.rows.iter().find(|row| row["name"] == name);
            let subject =
                Subject::row("kind-demo", "demo", row.expect("listed")).expect("a subject");
            backend
                .wait(backend.call::<Value>("k8s.subjectAccess", asks(&subject)))
                .unwrap()
        };

        let builder = answer_for("builder");
        assert_eq!(
            shown(&PERMISSIONS, &permissions(&builder)),
            [
                // In the answer's order: a URL before the resources. A rule
                // about a URL says it is one, so a "*" among the URLs is not
                // read as every resource.
                [
                    "URL /metrics",
                    "Whole cluster",
                    "—",
                    "get",
                    "—",
                    "—",
                    "—",
                    "—",
                    "—",
                    "—",
                    "ClusterRole view",
                    "ClusterRoleBinding view-all, ClusterRole view: get"
                ],
                [
                    "pods",
                    "Whole cluster",
                    "—",
                    "get",
                    "list",
                    "—",
                    "—",
                    "—",
                    "—",
                    "—",
                    "ClusterRole view",
                    "ClusterRoleBinding view-all, ClusterRole view: get, list"
                ],
                [
                    "deployments.apps",
                    "payments",
                    "api, web",
                    "get",
                    "—",
                    "—",
                    "—",
                    "update",
                    "—",
                    "—",
                    "Role editor",
                    "RoleBinding edit-here, Role editor: get, update"
                ],
            ]
        );
        assert_eq!(
            shown(&BINDINGS, &bindings(&builder)),
            [
                [
                    "view-all",
                    "ClusterRoleBinding",
                    "Whole cluster",
                    "ClusterRole view",
                    "Read",
                    "ServiceAccount payments/builder"
                ],
                [
                    "edit-here",
                    "RoleBinding",
                    "payments",
                    "Role editor",
                    "Read",
                    "ServiceAccount payments/builder"
                ],
            ]
        );

        // A binding to a role the cluster does not have is still a binding:
        // it is shown, and said to grant nothing.
        let alice = answer_for("alice");
        assert_eq!(
            shown(&PERMISSIONS, &permissions(&alice)),
            Vec::<Vec<String>>::new()
        );
        assert_eq!(
            shown(&BINDINGS, &bindings(&alice)),
            [[
                "ghost",
                "ClusterRoleBinding",
                "Whole cluster",
                "ClusterRole gone",
                "No such role, so it grants nothing",
                "User alice"
            ]]
        );
    }

    /// The design's matrix: a resource a row, and a column for each verb a
    /// reader looks for first, so "can it delete" is read down one column.
    #[test]
    fn a_permission_is_a_row_of_the_verbs_it_allows_named_as_kubectl_names_it() {
        let permission = |group: &str, resource: &str, url: Option<&str>, verbs: &[&str]| {
            let verbs: Vec<Value> = verbs
                .iter()
                .map(|verb| json!({ "verb": verb, "grants": [0] }))
                .collect();
            json!({
                "namespace": "payments", "group": group, "resource": resource,
                "resourceNames": [], "url": url, "verbs": verbs,
            })
        };
        let answer = json!({
            "grants": [
                { "kind": "RoleBinding", "name": "workers", "namespace": "payments",
                  "roleKind": "Role", "roleName": "ledger-worker", "roleState": "found", "matched": [] },
            ],
            "permissions": [
                permission("", "secrets", None, &["get"]),
                permission("coordination.k8s.io", "leases", None, &["get", "list", "watch", "create", "update", "patch"]),
                permission("", "pods/exec", None, &["create"]),
                permission("batch", "jobs", None, &["*"]),
                permission("", "", Some("/metrics"), &["get"]),
                permission("*", "*", None, &["deletecollection", "delete"]),
                permission("", "*", None, &["get"]),
                permission("", "users", None, &["impersonate"]),
            ],
            "unread": [],
        });
        let rows = shown(&PERMISSIONS, &permissions(&answer));
        // The resource, and what it says under each verb's heading: the
        // verb where it is allowed, which a screen reader is given and a
        // filter finds.
        let cells: Vec<Vec<&str>> = rows
            .iter()
            .map(|row| {
                row[..1]
                    .iter()
                    .chain(&row[3..9])
                    .map(String::as_str)
                    .collect()
            })
            .collect();
        assert_eq!(
            cells,
            [
                ["secrets", "get", "—", "—", "—", "—", "—"],
                [
                    "leases.coordination.k8s.io",
                    "get",
                    "list",
                    "watch",
                    "create",
                    "update",
                    "—"
                ],
                ["pods/exec", "—", "—", "—", "create", "—", "—"],
                // Every verb is each of these, and whatever else there is.
                [
                    "jobs.batch",
                    "get",
                    "list",
                    "watch",
                    "create",
                    "update",
                    "delete"
                ],
                // Not a resource: a rule for every URL is not one for every
                // resource, and the row says which it is.
                ["URL /metrics", "get", "—", "—", "—", "—", "—"],
                ["*.*", "—", "—", "—", "—", "—", "delete"],
                // Every resource of the core group is not every resource.
                ["* (core)", "get", "—", "—", "—", "—", "—"],
                // Allowed nothing that has a column: what it is allowed is
                // on the row all the same, and not six marks for "nothing".
                ["users", "—", "—", "—", "—", "—", "—"],
            ]
        );
        // The roles that grant it, once each, as the design's last column,
        // and beside the list the verbs that have no column.
        assert_eq!(rows[0][9..11], ["—", "Role ledger-worker"]);
        let other: Vec<&str> = rows.iter().map(|row| row[9].as_str()).collect();
        assert_eq!(
            other,
            [
                "—",
                "patch",
                "—",
                "*",
                "—",
                "deletecollection",
                "—",
                "impersonate"
            ]
        );
        let headings: Vec<&str> = PERMISSIONS.columns.iter().map(|c| c.heading).collect();
        // What limits a verb, a place or a few names, is read before it.
        assert_eq!(
            headings,
            [
                "Resource",
                "Scope",
                "Only named",
                "get",
                "list",
                "watch",
                "create",
                "update",
                "delete",
                "Other",
                "Granted by"
            ]
        );
        // All of it in the page the design draws, with nothing to scroll to.
        let wide: f32 = PERMISSIONS.columns.iter().map(|column| column.width).sum();
        assert!(wide <= 1156., "{wide}");
    }

    type Opened = (WindowHandle<Root>, Entity<Access>);

    fn open(cx: &mut TestAppContext, subject: Subject) -> Opened {
        cx.update(gpui_kit::init);
        let mut access = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| Access::new(subject, window, cx));
            access = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, access.unwrap())
    }

    fn see<R>(
        cx: &mut TestAppContext,
        opened: &Opened,
        look: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        cx.update_window(opened.0.into(), |_, window, cx| {
            window.render_frame(cx);
            look(window, cx)
        })
        .unwrap()
    }

    /// Wait for an answer from the backend's own threads, in real time.
    fn until(cx: &mut TestAppContext, opened: &Opened, done: impl Fn(&mut Window) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if see(cx, opened, |window, _| done(window)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the screen never got there");
    }

    type Asked = Arc<Mutex<Vec<Value>>>;

    /// Stand in for the cluster with `answer`, given how many times it was
    /// asked before. Gives what was asked.
    fn answering(
        cx: &mut TestAppContext,
        answer: impl Fn(usize) -> Result<Value, &'static str> + Send + Sync + 'static,
    ) -> Asked {
        let asked = Asked::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_answering(move |capability, input| {
                assert_eq!(capability, "k8s.subjectAccess");
                let mut asked = record.lock().unwrap();
                asked.push(input.clone());
                answer(asked.len() - 1).map_err(String::from)
            }))
        });
        cx.executor().allow_parking();
        asked
    }

    fn called(window: &Window, id: &'static str) -> Option<String> {
        let found = window.try_find(id)?;
        found.label().map(str::to_string)
    }

    fn rows(window: &mut Window) -> Vec<String> {
        let rows = window.find_all_by_role(Role::Row);
        rows.iter()
            .filter_map(|row| row.label().map(str::to_string))
            .collect()
    }

    /// Read, and wait until the list shown says something other than that
    /// it is reading.
    fn read(cx: &mut TestAppContext, opened: &Opened) {
        cx.update(|cx| opened.1.update(cx, |access, cx| access.load(cx)));
        until(cx, opened, |window| {
            let state = called(window, "page-state").unwrap_or_default();
            !rows(window).is_empty() || (!state.is_empty() && !state.starts_with("Reading"))
        });
    }

    /// Press the list a screen reader calls `list`.
    fn turn_to(cx: &mut TestAppContext, opened: &Opened, list: &str) {
        see(cx, opened, |window, cx| {
            let tabs = window.within("access-shows").find_all_by_role(Role::Tab);
            let tab = tabs.iter().find(|tab| tab.label() == Some(list));
            let at = tab.expect("offered").bounds().center();
            window.pointer_down(at, MouseButton::Left, cx);
            window.pointer_up(at, MouseButton::Left, cx);
        })
    }

    fn shows(window: &mut Window) -> Vec<String> {
        let tabs = window.within("access-shows").find_all_by_role(Role::Tab);
        let shown = tabs.iter().filter(|tab| tab.selected() == Some(true));
        shown
            .filter_map(|tab| tab.label().map(str::to_string))
            .collect()
    }

    /// An answer: one binding that grants `verbs` on pods, and one to a
    /// role the cluster does not have.
    fn answer(verbs: &[&str], unread: Value) -> Value {
        let verbs: Vec<Value> = verbs
            .iter()
            .map(|verb| json!({ "verb": verb, "grants": [0] }))
            .collect();
        let grant = |name: &str, role: &str, state: &str| {
            json!({
                "kind": "ClusterRoleBinding", "name": name, "namespace": null,
                "roleKind": "ClusterRole", "roleName": role, "roleState": state,
                "matched": [{ "kind": "ServiceAccount", "name": "builder", "namespace": "payments" }],
            })
        };
        json!({
            "grants": [grant("view-all", "view", "found"), grant("ghost", "gone", "missing")],
            "permissions": [{
                "namespace": null, "group": "", "resource": "pods",
                "resourceNames": [], "url": null, "verbs": verbs,
            }],
            "unread": unread,
        })
    }

    const COVERS: &str =
        "What RBAC bindings grant. A cloud IAM, a webhook or another authorizer can allow more.";

    /// The permissions and the bindings are two lists of one answer: one
    /// read fills both, and a read asked for in either is a read of both.
    #[gpui_kit::test]
    fn one_read_answers_both_lists_and_says_whose_they_are(cx: &mut TestAppContext) {
        let asked = answering(cx, |before| match before {
            0 => Ok(answer(&["get", "list"], json!([]))),
            _ => Ok(answer(&["get"], json!([]))),
        });
        let builder = subject("ServiceAccount", "payments", "builder");
        let opened = open(cx, builder.clone());
        read(cx, &opened);
        assert_eq!(*asked.lock().unwrap(), [asks(&builder)]);
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "access-name").as_deref(), Some("builder"));
            // A line as tall as its letters: a "g" is not cut at the foot.
            assert!(window.find("access-name").bounds().size.height >= px(26.));
            assert_eq!(
                called(window, "access-of").as_deref(),
                Some("ServiceAccount · payments · demo")
            );
            assert_eq!(called(window, "access-note").as_deref(), Some(COVERS));
            assert_eq!(shows(window), ["Permissions"]);
            assert_eq!(
                called(window, "list-count").as_deref(),
                Some("1 permission")
            );
            assert_eq!(
                rows(window),
                ["pods, Whole cluster, —, get, list, —, —, —, —, —, ClusterRole view"]
            );
            // Said as the verb, and drawn as the design's mark under the
            // verb's heading: two allowed, four not.
            let drawn = |mark: &'static str| {
                let mark = gpui_kit::ElementId::from(mark);
                let all = window.elements().into_iter();
                all.filter(|element| element.path().last() == Some(&mark))
                    .count()
            };
            assert_eq!((drawn("verb-allowed"), drawn("verb-not")), (2, 4));
            // The cluster is said once, beside whose access this is.
            assert!(window.try_find("list-cluster").is_none());
            // Both on the row's own line, as its words are.
            let middle = |mark: &'static str| {
                let mark = gpui_kit::ElementId::from(mark);
                let mut all = window.elements().into_iter();
                let found = all.find(|element| element.path().last() == Some(&mark));
                found.unwrap().bounds().center().y
            };
            let apart = (middle("verb-allowed") - middle("verb-not")).abs();
            assert!(apart <= px(1.), "{apart:?}");
        });

        turn_to(cx, &opened, "Bindings");
        see(cx, &opened, |window, _| {
            assert_eq!(shows(window), ["Bindings"]);
            assert_eq!(called(window, "list-count").as_deref(), Some("2 bindings"));
            assert_eq!(
                rows(window),
                [
                    "view-all, ClusterRoleBinding, Whole cluster, ClusterRole view, Read, ServiceAccount payments/builder",
                    "ghost, ClusterRoleBinding, Whole cluster, ClusterRole gone, No such role, so it grants nothing, ServiceAccount payments/builder",
                ]
            );
        });
        // Turning to the other list read nothing.
        assert_eq!(asked.lock().unwrap().len(), 1);

        // Refresh, pressed over the bindings, reads the permissions too.
        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |_| asked.lock().unwrap().len() == 2);
        turn_to(cx, &opened, "Permissions");
        until(cx, &opened, |window| {
            rows(window) == ["pods, Whole cluster, —, get, —, —, —, —, —, —, ClusterRole view"]
        });
        assert_eq!(asked.lock().unwrap().len(), 2);
    }

    /// An answer that could not list everything is not the whole answer,
    /// and on this page the difference is whether somebody may do a thing.
    #[gpui_kit::test]
    fn what_could_not_be_read_is_said_over_both_lists_and_nothing_is_counted_past_it(
        cx: &mut TestAppContext,
    ) {
        answering(cx, |_| {
            let mut partly = answer(
                &[],
                json!([
                    { "kind": "Role", "reason": "roles is forbidden", "namespaces": ["payments", "batch"] },
                    { "kind": "ClusterRoleBinding", "reason": "timed out", "namespaces": [] },
                ]),
            );
            partly["permissions"] = json!([]);
            Ok(partly)
        });
        let opened = open(cx, subject("ServiceAccount", "payments", "builder"));
        read(cx, &opened);
        let gaps = |window: &Window| {
            [
                "list-gap-0",
                "list-gap-0-reason",
                "list-gap-1",
                "list-gap-1-reason",
            ]
            .map(|id| called(window, id))
        };
        let said = [
            "The Roles in payments and batch could not be read.",
            "roles is forbidden",
            "The ClusterRoleBindings could not be read.",
            "timed out",
        ]
        .map(|said| Some(said.to_string()));
        see(cx, &opened, |window, _| {
            // Not "0 permissions", and not "No permissions in demo".
            assert_eq!(
                called(window, "list-count").as_deref(),
                Some("No permissions read")
            );
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("No permissions in what could be read of demo.")
            );
            assert_eq!(gaps(window), said);
        });
        turn_to(cx, &opened, "Bindings");
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "list-count").as_deref(),
                Some("At least 2 bindings")
            );
            assert_eq!(gaps(window), said);
        });
    }

    /// The cluster knows nothing of a user but the name, and a group's
    /// answer is not its members' whole answer. Each is told so.
    #[gpui_kit::test]
    fn a_user_and_a_group_are_told_what_their_answer_leaves_out(cx: &mut TestAppContext) {
        answering(cx, |_| Ok(answer(&["get"], json!([]))));
        let note_of = |cx: &mut TestAppContext, kind: &str| {
            let opened = open(cx, subject(kind, "", "alice"));
            see(cx, &opened, |window, _| {
                let of = called(window, "access-of").unwrap();
                assert_eq!(of, format!("{kind} · demo"));
                called(window, "access-note").unwrap()
            })
        };
        assert_eq!(
            note_of(cx, "User"),
            format!("{COVERS} Only the user's own name and the groups Kubernetes adds itself were looked for: the cluster does not know which other groups a user is in, and what those are granted is not shown.")
        );
        assert_eq!(
            note_of(cx, "Group"),
            format!("{COVERS} A member also holds what their own name and their other groups are granted.")
        );
    }

    /// A read asked for again makes the answer still on its way late; a
    /// refusal is said, with its reason, and can be asked again.
    #[gpui_kit::test]
    fn a_late_answer_is_not_shown_and_a_refusal_can_be_asked_again(cx: &mut TestAppContext) {
        let asked = answering(cx, |before| match before {
            0 => Ok(answer(&["get"], json!([]))),
            1 => Err("the cluster did not answer"),
            _ => Ok(answer(&["list"], json!([]))),
        });
        let opened = open(cx, subject("ServiceAccount", "payments", "builder"));
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                rows(window),
                ["pods, Whole cluster, —, get, —, —, —, —, —, —, ClusterRole view"]
            )
        });
        // The answer to a time of asking that is not the last.
        let late = answer(&["delete"], json!([]));
        cx.update(|cx| {
            opened
                .1
                .update(cx, |access, cx| access.arrived(0, Ok(late), cx))
        });
        see(cx, &opened, |window, _| {
            assert_eq!(
                rows(window),
                ["pods, Whole cluster, —, get, —, —, —, —, —, —, ClusterRole view"]
            )
        });

        read(cx, &opened);
        see(cx, &opened, |window, cx| {
            assert!(rows(window).is_empty());
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("The permissions of demo could not be listed.")
            );
            assert_eq!(
                called(window, "load-error").as_deref(),
                Some("the cluster did not answer")
            );
            window.click("retry", cx);
        });
        until(cx, &opened, |window| {
            rows(window) == ["pods, Whole cluster, —, —, list, —, —, —, —, —, ClusterRole view"]
        });
        assert_eq!(asked.lock().unwrap().len(), 3);
    }

    /// Rows are told apart by more than their name: two permissions on one
    /// resource differ in where they hold or which objects they are for.
    #[test]
    fn every_permission_and_binding_is_a_row_of_its_own() {
        let verbs = json!([{ "verb": "get", "grants": [0] }, { "verb": "*", "grants": [0, 1] }]);
        let permission = |namespace: Option<&str>, names: &[&str]| {
            json!({
                "namespace": namespace, "group": "*", "resource": "*",
                "resourceNames": names, "url": null, "verbs": verbs,
            })
        };
        let grant = |kind: &str, name: &str, state: &str| {
            json!({
                "kind": kind, "name": name, "namespace": null,
                "roleKind": "ClusterRole", "roleName": "admin", "roleState": state,
                "matched": [
                    { "kind": "Group", "name": "system:authenticated", "namespace": null },
                    { "kind": "User", "name": "alice", "namespace": null },
                ],
            })
        };
        let answer = json!({
            "grants": [grant("ClusterRoleBinding", "one", "found"), grant("ClusterRoleBinding", "two", "unread")],
            "permissions": [permission(None, &[]), permission(Some("payments"), &[]), permission(Some("payments"), &["api"])],
            "unread": [],
        });
        let rows = permissions(&answer);
        let mut keys: Vec<&str> = rows.iter().filter_map(|row| row["key"].as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), 3, "{rows:?}");
        // Wildcards as the role writes them, and each binding with the
        // verbs it is the one to grant.
        assert_eq!(
            shown(&PERMISSIONS, &rows)[2],
            [
                // Every verb is each of the matrix's, and named beside them.
                "*.*", "payments", "api", "get", "list", "watch", "create", "update", "delete",
                "*", "ClusterRole admin",
                "ClusterRoleBinding one, ClusterRole admin: get, *; ClusterRoleBinding two, ClusterRole admin: *"
            ]
        );
        assert_eq!(
            shown(&BINDINGS, &bindings(&answer))[1],
            [
                "two",
                "ClusterRoleBinding",
                "Whole cluster",
                "ClusterRole admin",
                "Could not be read, so what it grants is not known",
                "Group system:authenticated, User alice"
            ]
        );
    }
}
