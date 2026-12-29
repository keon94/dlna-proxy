//! The relay as a desktop app: a tray icon, and a window to change the settings while it runs.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod autostart;
mod form;
mod instance;
mod log_view;
mod settings_file;

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use clap::Parser;
use log::{error, info, warn};
use slint::{CloseRequestResponse, ComponentHandle};
use tokio::sync::watch;

use dlna_proxy::config::{Config, Settings};
use dlna_proxy::relay::{supervise, Status};
use instance::Request;

slint::include_modules!();

/// How long stopping may take when quitting. It includes telling receivers.
const QUIT_TIMEOUT: Duration = Duration::from_secs(4);

/// Relay a remote DLNA server, controlled from a tray icon.
#[derive(Parser)]
#[clap(version, about)]
struct Args {
    /// Settings file. Created when saving for the first time.
    #[clap(short, long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Start without opening the window.
    #[clap(long)]
    background: bool,

    /// Quit the app that is already running, if any, and wait until it is gone.
    #[clap(long)]
    quit: bool,

    /// Like --quit, and no longer start at sign-in. For uninstallers.
    #[clap(long, hide = true)]
    uninstall: bool,
}

/// Everything the window and the tray menu act on. Lives on the UI thread.
struct App {
    window: MainWindow,
    tray: Tray,
    path: PathBuf,
    settings: RefCell<Settings>,
    /// The settings the relay should run with, or none while it should be stopped.
    wanted: watch::Sender<Option<Arc<Config>>>,
}

impl App {
    fn open(&self) {
        // A window that is already open may be behind others; showing it again brings it to the front
        let window = self.window.window();
        if window.is_visible() {
            let _ = self.window.hide();
        }
        window.set_minimized(false);
        if let Err(e) = self.window.show() {
            error!(target: "dlnaproxy", "Couldn't open the window: {}", e);
        }
    }

    fn tell(&self, message: impl Into<slint::SharedString>, is_error: bool) {
        self.window.set_message(message.into());
        self.window.set_message_is_error(is_error);
    }

    fn show_settings(&self) {
        let form = form::from_settings(&self.settings.borrow());
        self.window.set_form(form.clone());
        self.window.set_saved_form(form);
    }

    fn save(&self) {
        let settings = match form::to_settings(&self.window.get_form(), &self.settings.borrow()) {
            Ok(settings) => settings,
            Err(e) => return self.tell(format!("{e:#}"), true),
        };
        let config = match Config::try_from(settings.clone()) {
            Ok(config) => config,
            Err(e) => return self.tell(format!("{e:#}"), true),
        };
        if let Err(e) = settings_file::save(&settings, &self.path) {
            return self.tell(format!("Couldn't save: {e:#}"), true);
        }

        // Saving for the first time also starts the relay
        let first_time = self.settings.borrow().description_url.is_none();
        *self.settings.borrow_mut() = settings;
        self.show_settings();
        self.tell("Saved.", false);
        log::set_max_level(config.verbose);
        if first_time || self.wanted.borrow().is_some() {
            self.run_with(Some(config));
        }
    }

    fn toggle(&self) {
        if self.wanted.borrow().is_some() {
            return self.run_with(None);
        }
        match Config::try_from(self.settings.borrow().clone()) {
            Ok(config) => self.run_with(Some(config)),
            Err(e) => {
                self.tell(format!("{e:#}"), true);
                self.open();
            }
        }
    }

    /// Start, stop or change the relay. Does nothing if only the log level is different.
    fn run_with(&self, config: Option<Config>) {
        self.window.set_active(config.is_some());
        self.tray.set_active(config.is_some());
        self.wanted.send_if_modified(|current| {
            let same = match (current.as_deref(), &config) {
                (None, None) => true,
                (Some(old), Some(new)) => *old == Config { verbose: old.verbose, ..new.clone() },
                _ => false,
            };
            if !same {
                *current = config.map(Arc::new);
            }
            !same
        });
    }
}

/// What the window and the tray show for a status: color, headline and details.
fn describe(status: &Status) -> (RelayState, &'static str, String) {
    match status {
        Status::Stopped => (RelayState::Stopped, "Stopped", "Devices can't find the server.".into()),
        Status::Starting => (RelayState::Waiting, "Starting", String::new()),
        Status::NoNetwork => (
            RelayState::Waiting,
            "Waiting for a network",
            "This computer isn't connected to a local network.".into(),
        ),
        Status::Running { address: Some(address) } => {
            (RelayState::Running, "Running", format!("Devices connect to {address}"))
        }
        Status::Running { address: None } => {
            (RelayState::Running, "Running", "Announcing the server.".into())
        }
        Status::ServerUnreachable { reason } => (RelayState::Waiting, "Server doesn't answer", reason.clone()),
        Status::Failed { reason } => {
            (RelayState::Waiting, "Couldn't start, trying again", reason.clone())
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let path = match args.config {
        Some(path) => std::path::absolute(path)?,
        None => settings_file::default_path().context("Could not find your settings folder")?,
    };

    let runtime = tokio::runtime::Runtime::new()?;
    if args.uninstall {
        autostart::set_enabled(false, &path)?;
    }
    if args.quit || args.uninstall {
        return runtime.block_on(instance::quit_running());
    }
    let Some(mut instance) = runtime.block_on(instance::claim())? else {
        // The app is already running and opens its window now
        return Ok(());
    };

    let (settings, problem) = match path.exists().then(|| Settings::load(&path)) {
        None => (Settings::default(), None),
        Some(Ok(settings)) => (settings, None),
        Some(Err(e)) => (Settings::default(), Some(format!("{}: {e:#}", path.display()))),
    };
    let log = log_view::init(&path.with_file_name("dlna-proxy.log"), settings.log_level())?;
    info!(target: "dlnaproxy", "dlna-proxy v{}, settings in {}", env!("CARGO_PKG_VERSION"), path.display());

    let _ = slint::set_xdg_app_id("dlna-proxy-tray");
    let (wanted, receiver) = watch::channel(None);
    let app = Rc::new(App {
        window: MainWindow::new()?,
        tray: Tray::new()?,
        path,
        settings: RefCell::new(settings),
        wanted,
    });

    app.show_settings();
    app.window.set_supports_iface(cfg!(any(target_os = "linux", target_os = "android")));
    app.window.set_start_at_sign_in(autostart::is_enabled());
    connect(&app);

    let status_sender = watch::Sender::new(Status::Stopped);
    let mut status = status_sender.subscribe();
    let supervisor = runtime.spawn(supervise(receiver, status_sender));

    let (window, tray) = (app.window.as_weak(), app.tray.as_weak());
    runtime.spawn(async move {
        loop {
            let (state, headline, detail) = describe(&status.borrow_and_update());
            let _ = window.upgrade_in_event_loop(move |window| {
                window.set_state(state);
                window.set_status(headline.into());
                window.set_detail(detail.into());
            });
            let _ = tray.upgrade_in_event_loop(move |tray| {
                tray.set_state(state);
                tray.set_status(headline.into());
            });
            if status.changed().await.is_err() {
                return;
            }
        }
    });

    let window = app.window.as_weak();
    runtime.spawn(async move {
        loop {
            let text = log.newest_first();
            let _ = window.upgrade_in_event_loop(move |window| window.set_log(text.into()));
            log.changed().await;
        }
    });

    let tray = app.tray.as_weak();
    runtime.spawn(async move {
        loop {
            match instance.next_request().await {
                Ok(Request::Open) => {
                    let _ = tray.upgrade_in_event_loop(|tray| tray.invoke_open());
                }
                Ok(Request::Quit) => {
                    let _ = slint::quit_event_loop();
                }
                Err(e) => {
                    warn!(target: "dlnaproxy", "Can't be opened by starting it again: {:#}", e);
                    return;
                }
            }
        }
    });

    #[cfg(unix)]
    runtime.spawn(async {
        use tokio::signal::unix::{signal, SignalKind};
        let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) else {
            return;
        };
        tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
        let _ = slint::quit_event_loop();
    });

    let ready = Config::try_from(app.settings.borrow().clone());
    let needs_attention = ready.is_err();
    if let Some(problem) = problem {
        app.tell(problem, true);
    } else if let (Err(e), true) = (&ready, app.path.exists()) {
        app.tell(format!("{e:#}"), true);
    }
    app.run_with(ready.ok());
    if !args.background || needs_attention {
        app.open();
    }

    slint::run_event_loop_until_quit()?;

    // Without a sender, the relay stops for good
    let _ = app.window.hide();
    drop(app);
    let _ = runtime.block_on(async { tokio::time::timeout(QUIT_TIMEOUT, supervisor).await });
    info!(target: "dlnaproxy", "Exiting!");
    runtime.shutdown_background();
    Ok(())
}

/// Hook the buttons and menu entries up. They hold the app weakly, or it could never be dropped.
fn connect(app: &Rc<App>) {
    macro_rules! on {
        ($component:ident . $setter:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = Rc::downgrade(app);
            app.$component.$setter(move |$($arg),*| {
                if let Some($app) = weak.upgrade() {
                    $body
                }
            });
        }};
    }

    on!(window.on_save, |app| app.save());
    on!(window.on_toggle, |app| app.toggle());
    on!(window.on_revert, |app| {
        app.show_settings();
        app.tell("", false);
    });
    on!(window.on_start_at_sign_in_changed, |app, enabled| {
        if let Err(e) = autostart::set_enabled(enabled, &app.path) {
            app.window.set_start_at_sign_in(autostart::is_enabled());
            app.tell(format!("Couldn't change this: {e:#}"), true);
        }
    });
    on!(tray.on_open, |app| app.open());
    on!(tray.on_toggle, |app| app.toggle());
    app.tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    // Closing the window leaves the relay running in the tray
    app.window.window().on_close_requested(|| CloseRequestResponse::HideWindow);
}
