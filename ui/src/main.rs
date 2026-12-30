// Windows: a window app, but tests inherit Cargo's console for their child processes.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod app_bundle;
mod badge;
mod bench;
mod commands;
mod configs;
mod control;
mod core_bin;
mod daemon;
#[cfg(target_os = "linux")]
mod desktop_entry;
mod files;
mod hc;
mod keys;
mod layout;
mod layout_sync;
mod links;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(target_os = "macos")]
mod macos_check;
mod mirror;
mod mirror_sync;
mod mod_files;
mod model;
mod mods;
mod persist;
mod place;
mod process_cwd;
mod programs;
mod relaunch;
mod remote_shell;
mod settings;
mod setup;
mod sound;
mod spawn;
mod sprites;
// Declared here, because `tests/shot_pixels.rs` includes `sprites.rs` and runs no unit tests.
#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "sprites/shape_tests.rs"]
mod sprite_shape_tests;
mod terminal;
mod vt;
mod win32_keys;
mod window;
mod wsl;

use gpui::*;

const HELP: &str = "\
egregore-ui: the egregore desktop app. With no arguments it opens the window.

Usage:
  egregore-ui                        open the window
  egregore-ui ls                     spaces, their tabs and terminals, in the open window
  egregore-ui do <command> [args]    run a command: --name api --argv '[\"pi\"]', or one JSON object
  egregore-ui commands               every command, its arguments, what it does
  egregore-ui status                 what the window shows, and any errors
  egregore-ui shot [file.png]        save the current window frame (default: egregore-shot.png)
  egregore-ui check <mod folder>     load a mod once and report what's wrong
  egregore-ui --skill                Agent Skill: driving the window, and where hc fits
  egregore-ui --version

The terminals run in herdr-core (`hc`), which keeps them alive when the
window closes. The daemon a bare `egregore` runs in the window stops with it.
`hc --help`: start, read, wait on and talk to terminals and agents. The app
shows them and arranges them in spaces and tabs.

Home: ~/.config/egregore-ui (EGREGORE_UI_HOME picks another).
";

/// The folder tests put their scratch data in: `HERDR_TEST_TMPDIR` if set, else /var/tmp.
#[cfg(test)]
fn test_tmp() -> std::path::PathBuf {
    std::env::var_os("HERDR_TEST_TMPDIR").map_or_else(|| "/var/tmp".into(), Into::into)
}

/// Runs the test called `name` again, in a process with an empty home of its own. Returns that home in the new
/// process, and `None` in the first one once the test has passed there.
#[cfg(test)]
fn home_of_its_own(name: &str) -> Option<std::path::PathBuf> {
    const RUNNING: &str = "EGREGORE_UI_TEST_WITH_HOME";
    if std::env::var_os(RUNNING).is_some_and(|running| running == name) {
        return std::env::var_os("EGREGORE_UI_HOME").map(Into::into);
    }
    let home = test_tmp().join(format!("egregore-ui-home-{}-{}", name.replace("::", "-"), std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .envs([(RUNNING, name.as_ref()), ("EGREGORE_UI_HOME", home.as_os_str())])
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    let printed = [output.stdout, output.stderr].concat();
    let printed = String::from_utf8_lossy(&printed);
    assert!(output.status.success() && printed.contains("1 passed"), "{printed}");
    None
}

/// A Windows window app has no console: answers to `egregore-ui ls` and the
/// like go to the terminal it was started from. Output already piped (agents,
/// scripts) keeps its pipes.
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    // Attaching would point the output at the console instead of the pipe or file.
    let out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if out.is_null() || out == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn link_check_path(args: &[String]) -> Option<&std::path::Path> {
    let mut paths = args.iter().filter(|arg| !matches!(arg.as_str(), "--print-spec" | "--watch" | "--dev"));
    let path = paths.next()?;
    (!path.starts_with('-') && paths.next().is_none()).then(|| std::path::Path::new(path))
}

fn prepare_wsl_check() -> Result<(), String> {
    if !cfg!(windows) || !settings::path().try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let Ok(choices) = settings::load_connection_choices() else { return Ok(()) };
    wsl::init(choices.wsl);
    if let Some(distro) = wsl::active() {
        // A check runs real mod operations. Never fall back to an unvalidated `hc`.
        let bin = core_bin::find(choices.core.as_deref())?.ok_or_else(|| {
            format!("No guest herdr-core found in WSL ({distro}); install it in Setup before checking mods.")
        })?;
        core_bin::use_core(bin);
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(target_os = "macos")]
    macos_check::startup(&args);
    #[cfg(windows)]
    if args.len() > 1 {
        attach_console();
    }
    // `egregore-ui check <mod>` / `egregore-ui types <mod>`: gpui-shell's own checker, with egregore's module installed.
    if matches!(args.get(1).map(String::as_str), Some("check" | "types")) {
        if args[1] == "check"
            && let Err(error) = prepare_wsl_check()
        {
            eprintln!("egregore-ui check: {error}");
            std::process::exit(1);
        }
        mods::install_check_policy();
        if args[1] == "check"
            && let Some(path) = link_check_path(&args[2..])
        {
            let dir = if path.is_file() { path.parent().unwrap_or(path) } else { path };
            // The parent of a bare file name is empty, and an empty path names no folder.
            let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
            match mods::check_folder(dir) {
                Ok(true) if dir.join("link.js").is_file() && !dir.join("main.js").is_file() => {
                    println!("check passed: {}", dir.display());
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("egregore-ui check: {error:#}");
                    std::process::exit(1);
                }
            }
        }
        herdr_shell::host::main_with_components(herdr_shell::FrozenComponentRegistry::default());
        return;
    }
    if matches!(args.get(1).map(String::as_str), Some("do" | "status" | "ls" | "commands" | "shot")) {
        std::process::exit(control::client(&args[1..]));
    }
    // Anything else from a shell answers in the shell; only a bare launch opens the window.
    match args.get(1).map(String::as_str) {
        // Already open on this home: that window comes to the front.
        None if control::raise_running() => return,
        None => {}
        Some("-h" | "--help" | "help") => return print!("{HELP}"),
        Some("--skill") => return print!("{}", include_str!("SKILL.md")),
        Some("-V" | "--version" | "version") => {
            return println!("egregore-ui {} ({})", env!("CARGO_PKG_VERSION"), env!("EGREGORE_COMMIT"));
        }
        Some(other) => {
            eprint!("egregore-ui: unknown argument {other:?}\n\n{HELP}");
            std::process::exit(2);
        }
    }

    #[cfg(target_os = "macos")]
    {
        app_bundle::enter();
        core_bin::fill_path();
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("EGREGORE_UI_LOG")
                // Keep gpui_shell=info for JS console logs (SCRIPT_TARGET = "gpui_shell::script").
                .unwrap_or_else(|_| "warn,egregore_ui=info,herdr_shell=info,gpui_shell=info".into()),
        )
        .init();

    // A first start sizes the app to the screen and the system's text size.
    let fresh = !settings::path().exists();
    // The core people installed; without one, the setup screen installs it.
    let choices = settings::load_connection_choices().unwrap_or_default();
    wsl::init(choices.wsl);
    let core: Result<std::sync::Arc<hc::Core>, setup::Need> = match core_bin::find(choices.core.as_deref()) {
        Err(error) => Err(setup::Need::Connect(error)),
        Ok(None) => Err(setup::Need::Install),
        Ok(Some(bin)) => {
            core_bin::use_core(bin);
            match hc::Core::connect() {
                // One that can't serve this app gets the screen that fixes it.
                Ok(core) => hc::check(&core.hello).map(|()| core).map_err(setup::Need::Fix),
                Err(e) => {
                    eprintln!("egregore-ui: {e:#}");
                    Err(setup::Need::connection(e))
                }
            }
        }
    };
    bench::start();
    if let Err(e) = mods::write_workspace() {
        eprintln!("egregore-ui: cannot write {}: {e}", mods::app_dir().display());
    }

    #[cfg(target_os = "linux")]
    desktop_entry::install();

    gpui_platform::application()
        // Mods run programs already; the user's own links (dotfiles, Nix) may point out.
        .with_assets(herdr_shell::AppAssets::new(mods::app_dir()).following_links())
        .run(move |cx| {
            // macOS keeps an app running without windows by default.
            cx.set_quit_mode(gpui::QuitMode::LastWindowClosed);
            let fonts = settings::BUNDLED_FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect();
            if let Err(e) = cx.text_system().add_fonts(fonts) {
                tracing::warn!("bundled fonts not loaded: {e:#}");
            }
            settings::note_fonts(cx.text_system().all_font_names());
            settings::load_home_fonts(cx);
            mods::init(cx);
            cx.on_app_quit(|cx| {
                if let Some(active) = wsl::active()
                    && settings::load_connection_choices().is_ok_and(|choices| choices.wsl.as_deref() != Some(active))
                {
                    wsl::keep_awake(false);
                }
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
                // Where the window was, for the next start (a quit never asks the window).
                for w in cx.windows() {
                    if let Some(w) = w.downcast::<window::AppWindow>() {
                        let _ = w.update(cx, |this, window, cx| {
                            this.drain_documents(window, cx);
                            this.close_mods_now(deadline, window, cx);
                            place::save(window, cx);
                        });
                    }
                }
                mods::finish_shared();
                async {}
            })
            .detach();
            #[cfg(target_os = "macos")]
            macos::init(cx);
            if fresh {
                let width = cx.primary_display().map(|d| f32::from(d.bounds().size.width));
                let zoom = settings::first_zoom(width);
                if zoom != 1.0 {
                    let _ = settings::write_person(&settings::Person { zoom, ..Default::default() });
                }
            }
            let requests = mods::install_policy();
            if let Some(tx) = mods::request_sender() {
                control::listen(tx);
            }
            match core {
                Ok(core) => open_main(core, requests, cx),
                Err(need) => setup::open(need, requests, cx),
            }
        });
}

/// The main window, on a connected core.
pub fn open_main(core: std::sync::Arc<hc::Core>, requests: async_channel::Receiver<mods::Request>, cx: &mut App) {
    let (window_bounds, display_id) = place::initial(cx);
    let options = WindowOptions {
        window_bounds: Some(window_bounds),
        display_id,
        // macOS: always see-through, so a layout can draw its own title bar
        // live; the app drags the window (window/titlebar.rs).
        titlebar: Some(TitlebarOptions {
            title: Some("egregore".into()),
            // Windows: hidden for good (it can't change live); the app draws it.
            appears_transparent: cfg!(any(target_os = "macos", windows)),
            traffic_light_position: cfg!(target_os = "macos").then(|| point(px(12.0), px(7.0))),
        }),
        app_owns_titlebar_drag: cfg!(target_os = "macos"),
        // Linux: open with the title bar the shipped layouts draw. Turning the
        // system's off on the first render, while KWin maps the window, shrinks
        // it to 20x20; turning it on later (a "system" layout) is fine.
        window_decorations: Some(WindowDecorations::Client),
        // egregore Dev and other side-by-side builds get their own dock icon.
        app_id: Some(
            std::env::var("EGREGORE_UI_ID").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "egregore-ui".into()),
        ),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| cx.new(|cx| window::AppWindow::new(core, requests, window, cx)))
        .expect("cannot open the egregore window");
    cx.activate(true);
}
