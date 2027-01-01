//! A resource's manifest: what the cluster holds of it, as YAML, read-only.
//!
//! It is read with `k8s.getManifest`, which answers a Secret with its
//! values and annotations blanked. Nothing here reads a Secret another way.

use gpui_kit::base::{h_flex, v_flex, StyledExt as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::label::Label;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::TestSupportExt as _;
use gpui_kit::{div, px, AnyElement, Context, EventEmitter, FocusHandle, ListState, Window};
use serde_json::{json, Value};

use crate::backend::Backend;
use crate::components::{LogView, ReadFailure, StateLine};
use crate::kinds::Kind;

/// What a manifest is read of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Of {
    /// What the cluster is asked by.
    pub asks: String,
    /// What a reader calls the cluster.
    pub cluster: String,
    /// What the API calls the kind, such as "Deployment".
    pub kind: &'static str,
    /// Empty for a kind that lives in none.
    pub namespace: String,
    pub name: String,
}

impl Of {
    /// The manifest of `row` of `kind`, if it has one to ask for.
    pub fn row(kind: &Kind, asks: &str, cluster: &str, row: &Value) -> Option<Self> {
        let named = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
        // The backend reads a kind that lives in a namespace from `default`
        // when none is named: the wrong object. Such a row has no manifest.
        let namespace = match kind.namespaced {
            true => Some(named("namespace")).filter(|namespace| !namespace.is_empty())?,
            false => "",
        };
        Some(Self {
            asks: asks.into(),
            cluster: cluster.into(),
            kind: kind.manifest?,
            namespace: namespace.into(),
            name: Some(named("name")).filter(|name| !name.is_empty())?.into(),
        })
    }
}

/// What `k8s.getManifest` is asked.
pub fn asks(of: &Of) -> Value {
    let mut asks = json!({ "context": of.asks, "kind": of.kind, "name": of.name });
    if !of.namespace.is_empty() {
        asks["namespace"] = json!(of.namespace);
    }
    asks
}

/// What was read of the manifest so far.
enum Read {
    Reading,
    Done(String),
    Failed(String),
}

/// The reader asked to go back to the list that what is shown in its place
/// was opened from: a manifest, or what a subject is granted.
pub struct Back;

/// One resource's manifest, in place of the list it was opened from.
pub struct Manifest {
    of: Of,
    /// How many times it was read: an answer to an earlier read is late.
    asked: usize,
    read: Read,
    scroll: ListState,
    /// The manifest's hold on the keyboard.
    focus: FocusHandle,
}

impl EventEmitter<Back> for Manifest {}

impl Manifest {
    pub fn new(of: Of, cx: &mut Context<Self>) -> Self {
        Self {
            of,
            asked: 0,
            read: Read::Reading,
            scroll: LogView::scroll(),
            focus: cx.focus_handle(),
        }
    }

    /// Read the manifest again, as an answer to this time of asking.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        self.read = Read::Reading;
        let asked = self.asked;
        let answer = cx
            .global::<Backend>()
            .call::<Value>("k8s.getManifest", asks(&self.of));
        cx.spawn(async move |this, cx| {
            let yaml = answer
                .await
                .and_then(|answer| match answer["yaml"].as_str() {
                    Some(yaml) => Ok(yaml.to_string()),
                    None => Err("k8s.getManifest answered without the manifest".to_string()),
                });
            // The reader may have gone back meanwhile.
            this.update(cx, |this, cx| this.arrived(asked, yaml, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Put the keyboard on the manifest: the control that opened it is gone
    /// by the time it is drawn.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// The answer to the read numbered `asked`. One of an earlier time is
    /// late: the reader asked again since.
    fn arrived(&mut self, asked: usize, read: Result<String, String>, cx: &mut Context<Self>) {
        if asked != self.asked {
            return;
        }
        self.read = match read {
            Ok(yaml) => {
                // From its top: that is where a manifest says what it is.
                self.scroll.reset(yaml.lines().count());
                Read::Done(yaml)
            }
            Err(reason) => Read::Failed(reason),
        };
        cx.notify();
    }
}

impl Render for Manifest {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Of {
            cluster,
            kind,
            namespace,
            name,
            ..
        } = &self.of;
        let of = match namespace.is_empty() {
            true => format!("{kind} · {cluster}"),
            false => format!("{kind} · {namespace} · {cluster}"),
        };
        let head = h_flex()
            .flex_none()
            .min_h(px(32.))
            .mx_5()
            .mt_4()
            .gap_3()
            .child(
                Button::new("yaml-back")
                    .outline()
                    .label("Back")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Back))),
            )
            // The name gives way before the controls do, and is cut.
            .child(
                div()
                    .id("yaml-name")
                    .test_support()
                    .aria_label(name.clone())
                    .min_w_0()
                    .child(
                        Label::new(name.clone())
                            .text_xl()
                            .font_semibold()
                            .truncate(),
                    ),
            )
            .child(StateLine::new("yaml-of", of).one_line())
            .child(div().flex_1())
            .child(
                Button::new("refresh")
                    .outline()
                    .label("Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            );
        let said = |line: StateLine| div().flex_none().px_5().child(line);
        // The backend blanks them; a reader should not take the blanks for
        // what the Secret holds.
        let note = (*kind == "Secret").then(|| {
            said(StateLine::new(
                "yaml-note",
                "A Secret's values and annotations are not shown here.",
            ))
        });
        let body: AnyElement = match &self.read {
            Read::Reading => said(StateLine::new(
                "page-state",
                format!("Reading the manifest of {name}"),
            ))
            .into_any_element(),
            Read::Failed(reason) => div()
                .px_5()
                .child(ReadFailure::new(
                    format!("The manifest of {name} could not be read."),
                    reason.clone(),
                    cx.listener(|this, _, _, cx| this.load(cx)),
                ))
                .into_any_element(),
            Read::Done(yaml) => v_flex()
                .flex_1()
                .min_h_0()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    LogView::new("yaml", yaml.clone(), &self.scroll)
                        .called("Manifest")
                        .keys(&self.focus),
                )
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(head)
            .children(note)
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui_kit::base::test_support::texts;
    use gpui_kit::base::Root;
    use gpui_kit::prelude::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{px, size, App, Entity, TestAppContext, Window, WindowHandle};
    use serde_json::{json, Value};
    use srelens_kube::client_cache::ClientCache;
    use srelens_kube::test_support::fake_api;

    use super::{asks, Back, Manifest, Of};
    use crate::backend::Backend;
    use crate::fixtures::backend_answering;

    type Opened = (WindowHandle<Root>, Entity<Manifest>);

    fn api() -> Of {
        Of {
            asks: "kind-demo".into(),
            cluster: "kind-demo".into(),
            kind: "Deployment",
            namespace: "payments".into(),
            name: "api".into(),
        }
    }

    /// The manifest alone in a window, with nothing asked.
    fn open(cx: &mut TestAppContext, of: Of) -> Opened {
        cx.update(gpui_kit::init);
        let mut manifest = None;
        let window = cx.open_window(size(px(1100.), px(700.)), |window, cx| {
            let view = cx.new(|cx| Manifest::new(of, cx));
            manifest = Some(view.clone());
            Root::new(view, window, cx)
        });
        (window, manifest.unwrap())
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

    /// Stand in for the cluster with `answer`. Gives what was asked.
    fn answering(cx: &mut TestAppContext, answer: Result<&'static str, &'static str>) -> Asked {
        let asked = Asked::default();
        let record = asked.clone();
        cx.update(|cx| {
            cx.set_global(backend_answering(move |capability, input| {
                assert_eq!(capability, "k8s.getManifest");
                record.lock().unwrap().push(input.clone());
                answer
                    .map(|yaml| json!({ "yaml": yaml }))
                    .map_err(String::from)
            }))
        });
        cx.executor().allow_parking();
        asked
    }

    fn called(window: &Window, id: &'static str) -> Option<String> {
        let found = window.try_find(id)?;
        found.label().map(str::to_string)
    }

    /// Read, and wait until something other than "Reading" is said.
    fn read(cx: &mut TestAppContext, opened: &Opened) {
        cx.update(|cx| opened.1.update(cx, |manifest, cx| manifest.load(cx)));
        until(cx, opened, |window| {
            let state = called(window, "page-state").unwrap_or_default();
            window.try_find("yaml").is_some()
                || (!state.is_empty() && !state.starts_with("Reading"))
        });
    }

    fn drawn(window: &Window) -> Vec<String> {
        let said = texts(window);
        let seen = said.iter().filter(|one| one.visible());
        seen.map(|one| one.text().to_string()).collect()
    }

    const YAML: &str =
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api\n  namespace: payments\n";

    #[gpui_kit::test]
    fn a_manifest_is_read_and_shown_from_its_top_with_whose_it_is(cx: &mut TestAppContext) {
        let mut long = String::from(YAML);
        for at in 0..300 {
            long.push_str(&format!("  line-{at}: value\n"));
        }
        let asked = answering(cx, Ok(long.leak()));
        let opened = open(cx, api());
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "yaml-name").as_deref(), Some("api"));
            assert_eq!(
                called(window, "yaml-of").as_deref(),
                Some("Deployment · payments · kind-demo")
            );
            assert_eq!(
                called(window, "yaml").as_deref(),
                Some("Manifest, 305 lines")
            );
            // A manifest is read from its top, and set in as it was written.
            let drawn = drawn(window);
            assert!(
                drawn.contains(&"apiVersion: apps/v1".to_string()),
                "{drawn:?}"
            );
            assert!(drawn.contains(&"  name: api".to_string()));
            assert!(!drawn.contains(&"  line-299: value".to_string()));
            assert!(window.try_find("page-state").is_none());
            // Nothing is said of values kept back where none are.
            assert!(window.try_find("yaml-note").is_none());
        });
        assert_eq!(*asked.lock().unwrap(), [asks(&api())]);

        see(cx, &opened, |window, cx| window.click("refresh", cx));
        until(cx, &opened, |_| asked.lock().unwrap().len() == 2);
    }

    #[gpui_kit::test]
    fn a_kind_that_lives_in_no_namespace_is_not_said_to_be_in_one(cx: &mut TestAppContext) {
        answering(cx, Ok("kind: Node\n"));
        let node = Of {
            kind: "Node",
            namespace: String::new(),
            name: "node-1".into(),
            ..api()
        };
        let opened = open(cx, node);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            assert_eq!(
                called(window, "yaml-of").as_deref(),
                Some("Node · kind-demo")
            );
        });
    }

    #[gpui_kit::test]
    fn a_manifest_that_cannot_be_read_says_why_and_reads_again_on_request(cx: &mut TestAppContext) {
        const REFUSAL: &str = "deployments.apps \"api\" is forbidden: User \"dev\" cannot get resource \"deployments\"";
        let asked = answering(cx, Err(REFUSAL));
        let opened = open(cx, api());
        read(cx, &opened);
        see(cx, &opened, |window, cx| {
            assert_eq!(
                called(window, "page-state").as_deref(),
                Some("The manifest of api could not be read.")
            );
            assert_eq!(called(window, "load-error").as_deref(), Some(REFUSAL));
            assert!(window.try_find("yaml").is_none());
            window.click("retry", cx);
        });
        until(cx, &opened, |_| asked.lock().unwrap().len() == 2);
    }

    #[gpui_kit::test]
    fn an_answer_to_an_earlier_read_of_a_manifest_is_not_shown(cx: &mut TestAppContext) {
        answering(cx, Ok(YAML));
        let opened = open(cx, api());
        read(cx, &opened);
        cx.update(|cx| {
            opened.1.update(cx, |manifest, cx| {
                let late = manifest.asked - 1;
                manifest.arrived(late, Ok("kind: Other\n".into()), cx);
                manifest.arrived(late, Err("late refusal".into()), cx);
            })
        });
        see(cx, &opened, |window, _| {
            assert_eq!(called(window, "yaml").as_deref(), Some("Manifest, 5 lines"));
            assert!(window.try_find("load-error").is_none());
        });
    }

    #[gpui_kit::test]
    fn back_asks_for_the_list_the_manifest_was_opened_from(cx: &mut TestAppContext) {
        answering(cx, Ok(YAML));
        let opened = open(cx, api());
        let went = Rc::new(Cell::new(0));
        let heard = went.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.1, move |_, _: &Back, _| heard.set(heard.get() + 1))
                .detach()
        });
        // Also while it reads, and when it could not be read.
        see(cx, &opened, |window, cx| {
            assert_eq!(called(window, "yaml-back").as_deref(), Some("Back"));
            window.click("yaml-back", cx);
        });
        assert_eq!(went.get(), 1);
    }

    /// The one kind whose manifest must not be shown whole. The blanking is
    /// the backend's; this is what the screen draws of a Secret read through
    /// the real registry, so that a change there or a second way of reading
    /// here cannot show a value unseen.
    #[gpui_kit::test]
    fn a_secret_is_drawn_without_its_values_or_annotations_and_says_so(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let cache = ClientCache::new_many(vec![]);
        let registry = srelens_registry::build_registry_with_paths_and_settings(
            cache.clone(),
            vec![],
            Some(dir.path().join("settings.json")),
        );
        let backend = Backend::new(registry).unwrap();
        backend.wait(async {
            let (client, _) = fake_api(|_| {
                json!({
                    "apiVersion": "v1", "kind": "Secret", "type": "Opaque",
                    "metadata": {
                        "name": "db", "namespace": "payments",
                        "annotations": { "example.test/last": "annotated-hunter2" },
                    },
                    "data": { "password": "c2VjcmV0LWh1bnRlcjI=" },
                    "stringData": { "token": "plain-hunter2" },
                })
            });
            cache.preload("kind-demo", client).await;
        });
        cx.update(|cx| cx.set_global(backend));
        cx.executor().allow_parking();
        let secret = Of {
            kind: "Secret",
            name: "db".into(),
            ..api()
        };
        let opened = open(cx, secret);
        read(cx, &opened);
        see(cx, &opened, |window, _| {
            let said = texts(window);
            let said: Vec<&str> = said.iter().map(|one| one.text()).collect();
            // It is the Secret, with its keys.
            assert!(said.contains(&"kind: Secret"), "{said:?}");
            assert!(
                said.iter().any(|line| line.contains("password")),
                "{said:?}"
            );
            for value in ["hunter2", "c2VjcmV0"] {
                assert!(!said.iter().any(|line| line.contains(value)), "{said:?}");
            }
            assert_eq!(
                called(window, "yaml-note").as_deref(),
                Some("A Secret's values and annotations are not shown here.")
            );
        });
    }
}
