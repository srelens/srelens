// A release build is a window, not a console program.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui_kit::component::TitleBar;
use gpui_kit::{
    px, size, App, AppContext as _, Bounds, TaskExt as _, TitlebarOptions, WindowAppearance,
    WindowBounds, WindowOptions,
};
use srelens_gpui::backend::Backend;
use srelens_gpui::settings::{theme_mode, Mode};
use srelens_gpui::shell::Shell;
use srelens_gpui::theme;
use srelens_kube::client_cache::ClientCache;

fn main() {
    // The desktop host's own registry, over this machine's kubeconfigs and the
    // settings file of the Tauri app: both apps read the same settings (#1172).
    let registry = srelens_registry::build_registry_with_paths_and_settings(
        ClientCache::new_many(srelens_registry::all_kubeconfig_paths()),
        srelens_registry::default_kubeconfig_paths(),
        srelens_registry::default_settings_path(),
    );
    let backend = Backend::new(registry).expect("the backend's runtime starts");
    // Read before the window opens, so it opens on the reader's own ground
    // and never repaints from one theme to the other. It is one local file.
    let settings = backend.wait(backend.settings());

    gpui_kit::application()
        // Every Lucide icon, not the kit's default hundred: the navigation's
        // group icons are among the rest.
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            let system = match cx.window_appearance() {
                WindowAppearance::Light | WindowAppearance::VibrantLight => Mode::Light,
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Mode::Dark,
            };
            theme::apply(
                theme_mode(settings.as_ref().unwrap_or(&Default::default()), system),
                cx,
            );
            cx.set_global(backend);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1440.), px(900.)),
                    cx,
                ))),
                window_min_size: Some(size(px(960.), px(600.))),
                // What the taskbar and the window switcher call the window.
                titlebar: Some(TitlebarOptions {
                    title: Some("srelens".into()),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |_, cx| {
                cx.new(|cx| {
                    let mut shell = Shell::new(settings, cx);
                    shell.load(cx);
                    shell
                })
            })
            .detach_and_log_err(cx);
            // One window: closing it ends the app on every platform.
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
