//! Foxlite — a minimal, memory-light browser built on the OS WebView (Tauri).
//!
//! One window hosts two kinds of webviews:
//!   - "chrome": our HTML/CSS/JS UI (tab bar + toolbar + bookmarks bar) on top
//!   - "tab-{id}": one per open tab. Holds either a bundled internal page
//!     (home/settings/history) or real web content below the chrome
//!     ("agent-{id}" for an agent's tab: no IPC at all — `state::label_for`).
//!
//! The Rust side owns tab state and positions the webviews; the chrome talks to
//! it over IPC commands and receives `state` / `chrome-data` events.

/// Debug-build logging to stderr (compiled out of release builds; the format
/// arguments are still type-checked and "used" so nothing warns).
macro_rules! dbg_log {
    ($($t:tt)*) => {
        if cfg!(debug_assertions) {
            eprintln!("[foxlite] {}", format!($($t)*));
        }
    };
}
pub(crate) use dbg_log;

mod agent;
mod bangs;
mod blocking;
mod blocklist;
mod bookmarks;
mod cli;
mod commands;
mod custom_theme;
mod downloads;
mod edit_menu;
mod error_page;
mod external_links;
mod full_screen;
mod groups;
mod headless;
mod home;
mod http_auth;
mod https_first;
mod import;
mod incoming;
mod layout;
mod menu;
mod native;
mod native_page;
mod native_panel;
mod native_privacy;
mod native_split;
mod own_pages;
mod page_world;
mod pages_read;
mod panes;
mod passwords;
mod privacy;
mod profiles;
mod quit;
mod reader;
mod reopen;
#[cfg(debug_assertions)]
mod selftest;
#[cfg(debug_assertions)]
mod selftest_privacy;
mod shortcuts;
mod sites;
mod split;
mod state;
mod store;
mod strip;
mod tabs;
mod toolbar;
mod translate;
mod update;
mod url_util;
mod user_agent;
mod watchdog;
mod webapp;
#[cfg(all(debug_assertions, target_os = "macos"))]
#[doc(hidden)]
pub mod webkit_probe;
/// Everything WebView2 and Win32: the Windows side of the `native*` modules.
#[cfg(windows)]
mod win;
mod windows;

use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Manager, RunEvent};

use state::BrowserState;

/// How often the memory saver checks for idle background tabs.
const DISCARD_TICK: Duration = Duration::from_secs(30);

/// The app's commands, for the chrome and the owner's tabs only
/// (`state::may_invoke`), and a tab only what the page of ours in it needs
/// (`own_pages::may_call`). Tauri lets any webview on a local origin call
/// them (capabilities gate only plugin commands here), so a webview that
/// isn't ours to trust — an agent's tab, a pop-up — is refused here even if
/// it ever showed one of Foxlite's pages.
fn guarded<R: tauri::Runtime>(
    handler: impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    let allowed = |invoke: &tauri::ipc::Invoke<R>| {
        let label = invoke.message.webview_ref().label();
        let command = invoke.message.command();
        let ok = state::may_invoke(label) && own_pages::may_call(label, command);
        if !ok {
            dbg_log!(
                "refused {command} from webview {label} ({})",
                own_pages::shown(label).unwrap_or("not one of our pages")
            );
        }
        ok
    };
    #[cfg(windows)]
    let handler = std::sync::Arc::new(handler);
    move |invoke| {
        if !allowed(&invoke) {
            invoke.resolver.reject("not allowed from this page");
            return true;
        }
        // On Windows a command arrives inside a callback of WebView2's, where
        // nothing that waits for WebView2 may run (`win`): a turn later, if
        // the page that asked is still there.
        #[cfg(windows)]
        {
            let handler = handler.clone();
            win::post(move || {
                if allowed(&invoke) {
                    handler(invoke);
                } else {
                    invoke.resolver.reject("not allowed from this page");
                }
            });
            true
        }
        #[cfg(not(windows))]
        handler(invoke)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // `foxlite mcp` / `foxlite ctl`: command-line clients of a running
    // Foxlite's control socket (`cli/`). Handled first, before anything
    // else — no Tauri, no window, no WebKit: the process stays a plain
    // command-line program and exits here.
    if let Some(code) = cli::maybe_run() {
        std::process::exit(code);
    }
    // Started by `foxlite headless` (`headless`)? Then nothing of the owner's
    // is touched from here on.
    if let Some(code) = headless::begin() {
        std::process::exit(code);
    }
    // Here to remove an installed site (`win/apps.rs`)? Then only for that.
    #[cfg(windows)]
    if let Some(code) = win::apps::helper() {
        std::process::exit(code);
    }
    // Started in the background by an agent client (`open -g -j … --args
    // --background`): no window comes to the front.
    if std::env::args().skip(1).any(|a| a == "--background") {
        agent::BACKGROUND_LAUNCH.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    // Self-tests (debug builds): an unknown one, or one on the real profile,
    // exits here — before any window, store or web app.
    #[cfg(debug_assertions)]
    selftest::preflight();
    // An installed web app (`webapp`)? Then this process runs as that app —
    // refreshed first from a changed Foxlite, which may restart it.
    webapp::boot();
    let builder = tauri::Builder::default().manage(Mutex::new(BrowserState::new()));
    // (Windows has no menu bar here: ☰, right clicks and the keyboard.)
    #[cfg(not(windows))]
    let builder = builder.menu(menu::build);
    builder
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        .register_uri_scheme_protocol("wallpaper", wallpaper_protocol)
        .invoke_handler(guarded(tauri::generate_handler![
            commands::navigate,
            commands::focus_page,
            commands::show_tab_menu,
            commands::show_window_menu,
            commands::show_address_menu,
            commands::paste_and_go,
            commands::new_window,
            commands::get_downloads,
            commands::cancel_download,
            commands::retry_download,
            commands::remove_download,
            commands::clear_downloads,
            commands::open_download,
            commands::reveal_download,
            commands::open_downloads_folder,
            commands::choose_download_dir,
            commands::show_site_menu,
            commands::get_sites,
            commands::set_site_permission,
            commands::forget_site,
            commands::set_site_blocking,
            external_links::set_site_app,
            passwords::commands::passwords_list,
            passwords::commands::passwords_show,
            passwords::commands::passwords_copy,
            passwords::commands::passwords_add,
            passwords::commands::passwords_edit,
            passwords::commands::passwords_ask_first,
            passwords::commands::passwords_restore,
            passwords::commands::passwords_delete,
            passwords::commands::passwords_delete_all,
            passwords::commands::passwords_ask_again,
            passwords::commands::passwords_start_over,
            passwords::commands::passwords_import,
            passwords::commands::passwords_export,
            commands::tear_off_tab,
            commands::toggle_split,
            commands::set_chrome_style,
            commands::drop_tab,
            commands::drop_group,
            commands::tear_off_group,
            commands::toggle_group_collapsed,
            commands::show_group_menu,
            commands::rename_group,
            commands::toggle_pinned,
            commands::toggle_muted,
            commands::suggest,
            commands::suggestions,
            commands::switcher_pick,
            commands::switcher_cancel,
            commands::set_chrome_overlay,
            commands::toggle_vertical_tabs,
            commands::set_layout,
            commands::toggle_toolbar,
            commands::toggle_sidebar_collapsed,
            commands::set_chrome_reveal,
            commands::set_chrome_toast,
            commands::go_home,
            commands::menu_action,
            commands::new_tab,
            commands::new_incognito_tab,
            commands::open_url_new_tab,
            commands::close_tab,
            commands::select_tab,
            commands::reopen_closed_tab,
            commands::go_back,
            commands::go_forward,
            reopen::show_page_list,
            reopen::last_session_offered,
            reopen::reopen_last_session,
            commands::reload,
            commands::stop_loading,
            commands::request_state,
            commands::open_settings,
            commands::open_history,
            commands::show_menu,
            #[cfg(windows)]
            commands::menu_rows,
            #[cfg(windows)]
            commands::run_menu_row,
            #[cfg(windows)]
            commands::bookmarks_in,
            commands::reveal_path,
            commands::toggle_devtools,
            commands::view_source,
            commands::get_view_source,
            commands::reload_ignoring_cache,
            commands::clear_site_data,
            commands::find_in_page,
            commands::find_clear,
            commands::zoom_in,
            commands::zoom_out,
            commands::zoom_reset,
            commands::set_chrome_height,
            commands::memory_report,
            commands::free_memory,
            commands::get_settings,
            commands::set_settings,
            home::home_sites,
            home::customise_home,
            home::hide_home_site,
            home::set_look,
            custom_theme::try_theme,
            custom_theme::save_theme,
            custom_theme::delete_theme,
            home::set_home_background,
            home::add_home_site,
            home::remove_home_site,
            commands::blocker_status,
            commands::system_reduce_transparency,
            commands::blocklist_info,
            blocklist::refresh::blocklist_status,
            blocklist::refresh::update_blocklists_now,
            commands::set_wallpaper,
            commands::toggle_bookmarks_bar,
            commands::add_bookmark,
            commands::get_bookmark_tree,
            commands::add_bookmark_folder,
            commands::edit_bookmark,
            commands::delete_bookmark,
            commands::rename_bookmark_folder,
            commands::delete_bookmark_folder,
            commands::move_bookmark,
            commands::move_bookmark_folder,
            commands::show_bookmark_folder,
            commands::show_bookmark_menu,
            commands::export_bookmarks,
            commands::import_sources,
            commands::import_browser_data,
            commands::bookmark_current,
            commands::get_history,
            pages_read::search_pages,
            pages_read::forget_read_page,
            pages_read::forget_read_pages,
            pages_read::pages_kept,
            commands::clear_history,
            commands::delete_history_entry,
            commands::clear_history_range,
            incoming::default_browser_status,
            incoming::make_default_browser,
            shortcuts::get_shortcuts,
            shortcuts::set_shortcut,
            shortcuts::reset_shortcuts,
            shortcuts::capture_shortcut,
            translate::translate_info,
            update::update_status,
            update::check_for_updates,
            update::download_update,
            update::open_update_page,
            bangs::list_bangs,
            privacy::privacy_status,
            profiles::list_profiles,
            profiles::add_profile,
            profiles::rename_profile,
            profiles::set_profile_color,
            profiles::delete_profile,
            profiles::open_profile,
            profiles::show_profiles_menu,
            profiles::settings_section,
            webapp::install::webapp_list,
            webapp::install::webapp_open,
            webapp::install::webapp_uninstall,
            agent::agent_status,
            agent::agent_stop_all,
            agent::agent_disconnect,
            agent::agent_forget,
            agent::agent_copy,
            agent::agent_install_cli,
        ]))
        .setup(|app| {
            // (No icon in the Dock for one that shows nothing.)
            #[cfg(target_os = "macos")]
            if headless::active() {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            let handle = app.handle().clone();
            #[cfg(windows)]
            win::init(&handle);
            if headless::active() {
                set_up_headless(&handle);
                return Ok(());
            }
            // Another Foxlite with this data is running: it has been told
            // what to open.
            #[cfg(windows)]
            if !win::incoming::first_copy(&handle) {
                std::process::exit(0);
            }
            let (startup, session, look) = init_services(&handle);
            handle.manage(Mutex::new(look));
            #[cfg(windows)]
            win::sheet::choose(&handle);
            // HTTPS-first hooks, tracking prevention, the quit hook (clear on
            // exit) — before the first page loads.
            privacy::init(&handle);
            // Data stores of deleted profiles, while nothing uses them.
            profiles::init(&handle);
            pages_read::init(&handle);
            if webapp::active() {
                // An installed web app: its one window, where it was.
                webapp::open_window(&handle, session);
            } else {
                windows::open_startup_windows(&handle, &startup, session);
            }
            // Saved shortcuts onto the menu, "Translate Page" into the page
            // menu; then links other apps sent while we were starting.
            shortcuts::init(&handle);
            translate::init(&handle);
            // View ▸ layout radio items: the menu bar was built before the
            // settings were loaded.
            menu::sync_layout(&handle);
            incoming::startup_done(&handle);
            start_background_work(&handle);
            // Agent control: the socket, when the owner turned it on.
            agent::init(&handle);
            // ⌃⇥ / ⌃⇧⇥ / Esc / ⌃-release for the MRU tab switcher, whichever
            // webview has focus. (A web app has no tabs to switch: its page
            // keeps those keys.)
            if !webapp::active() {
                let key_handle = handle.clone();
                native::install_key_monitor(Box::new(move |action| {
                    tabs::on_key(&key_handle, action)
                }));
            }
            #[cfg(debug_assertions)]
            selftest::maybe_start(&handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Foxlite")
        .run(|app, event| {
            // Links / HTML files from other apps (Foxlite as the browser).
            #[cfg(target_os = "macos")]
            if let RunEvent::Opened { urls } = &event {
                incoming::opened(app, urls.clone());
            }
            // "Clear when Foxlite quits" with WebKit data to clear: quit
            // through AppKit instead, which waits for it (see `privacy.rs`).
            if let RunEvent::ExitRequested { api, .. } = &event {
                if privacy::exit_requested(app) {
                    api.prevent_exit();
                    return;
                }
            }
            if matches!(event, RunEvent::Exit) {
                reopen::on_exit(app);
                privacy::on_exit(app);
                passwords::commands::on_exit();
                headless::on_exit();
            }
            // Make sure the last few seconds of history/session hit the disk.
            if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
                store::flush(app);
            }
            #[cfg(windows)]
            if matches!(event, RunEvent::Exit) {
                win::leave();
            }
        });
}

/// What a headless Foxlite (`headless`) needs of all this: pages, the
/// protections on them, and the socket it is driven through.
fn set_up_headless(handle: &AppHandle) {
    let (_, _, look) = init_services(handle);
    handle.manage(Mutex::new(look));
    privacy::init(handle);
    windows::open_unseen(handle);
    agent::init(handle);
    headless::watch(handle);
}

/// Serves the uploaded home-page wallpaper (`wallpaper://localhost/current`)
/// straight from disk, so the image never travels through JSON/IPC. Only that
/// one path is served, only raster types, and the response is sandboxed —
/// custom schemes count as a *local* origin for IPC, so nothing scriptable may
/// ever be served here. And only to the pages of ours that show it: a site
/// that asks is told there is none.
fn wallpaper_protocol(
    ctx: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let not_found = || {
        tauri::http::Response::builder()
            .status(404)
            .header("Cache-Control", "no-store")
            .body(Vec::new())
            .unwrap_or_default()
    };
    if !own_pages::shows_wallpaper(ctx.webview_label()) {
        dbg_log!("no wallpaper for webview {}", ctx.webview_label());
        return not_found();
    }
    // macOS/Linux: wallpaper://localhost/current — Windows: http://wallpaper.localhost/current
    if request.uri().path().trim_start_matches('/') != "current" {
        return not_found();
    }
    match store::load_wallpaper_image(ctx.app_handle()) {
        Some((mime, bytes)) => tauri::http::Response::builder()
            .header("Content-Type", mime)
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", "sandbox; default-src 'none'")
            .header("Cache-Control", "max-age=31536000, immutable")
            .body(bytes)
            .unwrap_or_default(),
        None => not_found(),
    }
}

/// Load persisted data and register the managed services (store, saver +
/// memory-saver tick, layout cache, ad blocker). Returns what the rest of
/// setup needs: (startup mode, last session's windows, window look).
fn init_services(handle: &AppHandle) -> (String, Vec<store::SessionWindow>, windows::Look) {
    let (store, migrated) = store::load(handle);
    if store.fresh {
        edit_menu::check_spelling_by_default();
    }
    let startup = store.settings.startup.clone();
    // (Nobody closed that one: its tabs come back, whatever the setting says.)
    #[cfg(windows)]
    let startup = if win::started_over() {
        "restore".to_string()
    } else {
        startup
    };
    let session = store.session.clone();
    // Frosted glass is a macOS vibrancy feature; elsewhere the window is a
    // plain opaque frame (a transparent window without a blur would just show
    // the desktop through the chrome).
    let opaque = windows::reduce_transparency(&store.settings);
    // "system" resolved against macOS's appearance now; the chrome reports
    // later flips (`windows::set_frame_dark`).
    let dark = windows::theme_dark(&store.settings.theme);
    #[cfg(windows)]
    windows::tell_theme(handle, &store.settings.theme);
    {
        let prefs = layout::Prefs::of(&store.settings);
        let mut state = handle
            .state::<Mutex<BrowserState>>()
            .inner()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.layout = prefs;
        if prefs.layout == layout::Layout::Compact {
            state.strip_layout = prefs.layout;
        }
    }
    handle.manage(Mutex::new(store));

    // One housekeeping thread: debounced saves + the 30 s tick that runs the
    // memory saver (webview ops must run on the main thread, so it hops there)
    // and the main-thread stall detector.
    store::start_saver(
        handle,
        Some((DISCARD_TICK, |h: &AppHandle| {
            watchdog::tick(h);
            update::tick(h);
            blocklist::refresh::tick(h);
            let inner = h.clone();
            let _ = h.run_on_main_thread(move || {
                tabs::discard_idle(&inner);
                #[cfg(windows)]
                {
                    win::memory::still_the_idle(&inner);
                    win::memory::give_back_the_unused();
                }
            });
        })),
    );
    if migrated {
        store::touch(handle, store::Dirty::Settings);
    }
    layout::init(handle);
    downloads::init(handle);
    tabs::install_find_hook(handle);

    // Ad/tracker rules (EasyList & co.): loaded from WebKit's compiled-list
    // cache when this rule set — this build's, or the last refresh's — was
    // compiled before, otherwise compiled once (async, a few seconds).
    native::blocker_init(
        handle,
        blocklist::refresh::startup_set(handle),
        tabs::on_blocker_ready,
    );

    (startup, session, windows::Look { opaque, dark })
}

/// Wire WebKit's page-level callbacks (see `native::install_page_hooks`) to
/// the tab controller. Both callbacks arrive inside a WebKit delegate callout,
/// so the real work is deferred to the next run-loop turn.
pub(crate) fn install_page_hooks(handle: &AppHandle, chrome: &str) {
    // (Windows needs none for it, and a headless Foxlite has none there.)
    let chrome = handle.get_webview(chrome);
    if chrome.is_none() && !cfg!(windows) {
        return;
    }
    let link_app = handle.clone();
    let close_app = handle.clone();
    let perm_app = handle.clone();
    let remember_app = handle.clone();
    let closed_app = handle.clone();
    let cancel_app = handle.clone();
    let elsewhere_app = handle.clone();
    let reveal_app = handle.clone();
    let split_app = handle.clone();
    let engine_app = handle.clone();
    let search_app = handle.clone();
    let wakes_app = handle.clone();
    let empty_app = handle.clone();
    // Per-site blocking: asked for every page a tab or pop-up loads.
    let blocking_app = handle.clone();
    native_privacy::set_blocking_lookup(Box::new(move |host, private| {
        blocking::on_for(&blocking_app, host, private)
    }));
    // Sites' own login prompts (HTTP authentication).
    http_auth::init(handle);
    external_links::init(handle);
    // Foxlite's isolated world in the owner's pages: the reader and saved
    // passwords.
    let page_app = handle.clone();
    page_world::set_handler(Box::new(move |m| {
        if !reader::on_message(&page_app, &m) {
            passwords::on_message(&page_app, m);
        }
    }));
    // Split view: the divider and "a click in a pane focuses it".
    if let Some(chrome) = &chrome {
        split::install(handle, chrome);
    }
    native::install_page_hooks(
        chrome.as_ref(),
        native::PageHooks {
            open_link: Box::new(move |label, url, foreground| {
                let Ok(url) = url::Url::parse(&url) else {
                    return;
                };
                let label = label.to_string();
                tabs::defer_main(&link_app, move |app| {
                    tabs::open_link_from(app, &label, url, foreground)
                });
            }),
            close_window: Box::new(move |ns_window| {
                tabs::close_popup_window(&close_app, ns_window)
            }),
            permission: Box::new(move |label, host, what, private| {
                sites::saved_permission(&perm_app, label, host, what, private)
            }),
            remember_permission: Box::new(move |label, host, what, allowed, private| {
                sites::remember_permission(&remember_app, label, host, what, allowed, private)
            }),
            close_tab: Box::new(move |label| tabs::page_closed(&closed_app, label)),
            close_cancelled: Box::new(move |label| tabs::close_cancelled(&cancel_app, label)),
            open_link_elsewhere: Box::new(move |label, url, private| {
                let Ok(url) = url::Url::parse(&url) else {
                    return;
                };
                let label = label.to_string();
                tabs::defer_main(&elsewhere_app, move |app| {
                    tabs::open_link_elsewhere(app, &label, url, private)
                });
            }),
            reveal_tab: Box::new(move |label| tabs::reveal(&reveal_app, label)),
            tab_wakes: Box::new(move |label| tabs::tab_wakes(&wakes_app, label)),
            empty_page: Box::new(move |label| tabs::close_empty(&empty_app, label)),
            open_link_split: Box::new(move |label, url| {
                let Ok(url) = url::Url::parse(&url) else {
                    return;
                };
                let label = label.to_string();
                tabs::defer_main(&split_app, move |app| split::open_link(app, &label, url));
            }),
            search_engine: Box::new(move || {
                url_util::engine_name(&store::lock(&engine_app).settings.search_engine)
            }),
            search: Box::new(move |label, text| {
                let label = label.to_string();
                tabs::defer_main(&search_app, move |app| {
                    tabs::search_from(app, &label, &text)
                });
            }),
        },
    );
}

/// Platform fallbacks that need a timer. On macOS and Windows the address bar
/// is event-driven (`native.rs`, `win/nav.rs`) and the memory-saver tick lives
/// on the housekeeping thread, so nothing runs here.
fn start_background_work(handle: &AppHandle) {
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        // Low-frequency poll of the active tab's `location.href` for
        // single-page-app URL changes.
        let url_handle = handle.clone();
        std::thread::Builder::new()
            .name("foxlite-url-poll".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(1500));
                let h = url_handle.clone();
                let _ = url_handle.run_on_main_thread(move || tabs::poll_active_url(&h));
            })
            .ok();
    }
    let _ = handle;
}
