#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Silentium: one file the user keeps where they like. It shows the apps of the ecosystem, installs them as usual
//! Windows programs (`%LOCALAPPDATA%\Programs\Silentium\<App>`, a Start menu shortcut, a line in «Приложения»),
//! updates and starts them. Windows removes an app through a silent service copy of the launcher
//! (`install::place_service_copy`). It sees the apps of that folder however they got there (an app downloaded alone
//! puts itself there, `core\src\install_self.rs`) and an app anywhere else the user points it to.

#[path = "../core/src/app_theme.rs"]
mod app_theme;
mod catalog;
mod demo;
mod embedded;
mod follow;
#[path = "../core/src/http.rs"]
mod http;
mod install;
mod landscape;
mod remote;
#[cfg(feature = "dev")]
#[path = "../core/src/headless.rs"]
mod headless;
#[path = "../core/src/mod.rs"]
mod silentium;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use catalog::{App, Catalog};
use silentium::install_self::recorded_version;
use silentium::manifest::shown_version;
use silentium::registration;
use slint::winit_030::winit::event::WindowEvent;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

slint::include_modules!();

const APP_NAME: &str = "Silentium";

/// What the user chose about the files of an app: a check box for each list, and what is switched off in it.
#[derive(Clone)]
struct FormatsChoice {
    default_on: bool,
    default_off: Vec<String>,
    open_on: bool,
    open_off: Vec<String>,
}

impl Default for FormatsChoice {
    fn default() -> Self {
        Self { default_on: true, default_off: Vec::new(), open_on: true, open_off: Vec::new() }
    }
}

impl FormatsChoice {
    /// The app is the default program for these.
    fn default_for(&self, formats: &FormatsOf) -> Vec<String> {
        formats.offered.iter().filter(|ext| self.default_on && !self.default_off.contains(ext)).cloned().collect()
    }

    /// The two lists of its record (`InstalledApp`).
    fn turned_off(&self, formats: &FormatsOf) -> (Vec<String>, Vec<String>) {
        let default = self.default_for(formats);
        let open_off: Vec<String> = formats.others.iter().filter(|ext| !self.open_on || self.open_off.contains(ext)).cloned().collect();
        let off = formats.offered.iter().filter(|ext| !default.contains(ext)).chain(&open_off).cloned().collect();
        (off, open_off)
    }
}

/// The formats of an app: those it is made for, to be their default program, and those it can open as well.
struct FormatsOf {
    offered: Vec<String>,
    others: Vec<String>,
}

impl FormatsOf {
    fn new(groups: &[catalog::FileType]) -> Self {
        let offered = silentium::manifest::extensions(groups, true, &[]);
        let others = silentium::manifest::extensions(groups, false, &[]).into_iter().filter(|ext| !offered.contains(ext)).collect();
        Self { offered, others }
    }
}

/// What the thread of a job tells the window: how far it is (`install::apply`), and how it ended — an error beside the
/// work that is done.
enum News {
    Progress(f32),
    Done(std::io::Result<Option<std::io::Error>>),
}

/// An app that is being installed, updated or removed.
struct Job {
    name: String,
    remove: bool,
    update: bool,
    progress: f32,
    news: Receiver<News>,
}

struct Launcher {
    ui: slint::Weak<MainWindow>,
    root: PathBuf,
    current_exe: PathBuf,
    catalog: RefCell<Option<(Arc<Catalog>, Option<PathBuf>)>>,
    recorded: RefCell<silentium::apps::InstalledApps>,
    jobs: RefCell<HashMap<String, Job>>,
    jobs_timer: Timer,
    /// How the last jobs ended, while the message about them is on the screen.
    ended: RefCell<Vec<String>>,
    catalog_task: Timer,
    catalog_period: Timer,
    toast_timer: Timer,
    /// The list of formats that is being chosen, and what was chosen for apps that aren't installed yet.
    formats: Rc<VecModel<Format>>,
    chosen: RefCell<HashMap<String, FormatsChoice>>,
    online: Cell<bool>,
    native_registration: bool,
    demo: Rc<demo::Demo>,
}

impl Launcher {
    /// A message over the bottom of the window; it goes away by itself.
    fn toast(&self, text: impl Into<SharedString>, long: bool) {
        let Some(window) = self.ui.upgrade() else { return };
        window.set_toast(text.into());
        window.set_toast_shown(true);
        let weak = self.ui.clone();
        self.ended.take();
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(if long { 7 } else { 4 }), move || {
            if let Some(window) = weak.upgrade() {
                window.set_toast_shown(false);
            }
        });
    }

    fn open(&self, path: &Path) {
        let Some(window) = self.ui.upgrade() else { return };
        match Catalog::open(path) {
            Ok((data, base)) => {
                self.online.set(false);
                *self.catalog.borrow_mut() = Some((Arc::new(data), Some(base)));
                window.set_page(Page::Apps);
                self.toast("Каталог открыт", false);
                self.refresh(&window);
            }
            Err(error) => self.toast(format!("Не удалось открыть каталог: {error}"), true),
        }
    }

    fn refresh_remote(self: &Rc<Self>) {
        if !self.online.get() {
            return;
        }
        let Some(window) = self.ui.upgrade() else { return };
        if self.catalog.borrow().is_none()
            && let Some(data) = remote::cached()
        {
            *self.catalog.borrow_mut() = Some((Arc::new(data), None));
            self.refresh(&window);
        }
        window.set_loading(true);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(remote::read());
        });
        let owner = Rc::downgrade(self);
        self.catalog_task.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(launcher) = owner.upgrade() else { return };
            let result = match receive.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Err(std::io::Error::other("Проверка прервана")),
            };
            launcher.catalog_task.stop();
            let Some(window) = launcher.ui.upgrade() else { return };
            window.set_loading(false);
            if !launcher.online.get() {
                return;
            }
            match result {
                Ok(data) => {
                    *launcher.catalog.borrow_mut() = Some((Arc::new(data), None));
                    launcher.refresh(&window);
                    launcher.offer_own_update(&window);
                }
                // No connection or no catalog yet: the installed apps are on the screen, nothing to report.
                Err(_) => launcher.refresh(&window),
            }
        });
    }

    fn row(&self, app: &App) -> (u8, Listing) {
        let records = self.recorded.borrow();
        let installed = records.get(&app.id).filter(|entry| self.root.join(&entry.exe).is_file());
        let priority = match installed {
            Some(entry) if catalog::newer(&entry.version, &app.package.version) => 0,
            Some(_) => 1,
            None => 2,
        };
        let state = match installed {
            Some(entry) if priority == 0 => format!("Установлено: {} · вышла {}", shown_version(&entry.version), shown_version(&app.package.version)),
            Some(entry) => format!("Установлено · {}", shown_version(&entry.version)),
            None => shown_version(&app.package.version),
        };
        let brief = match installed {
            Some(entry) if priority == 0 => {
                let (old, new) = (shown_version(&entry.version), shown_version(&app.package.version));
                // The stage is said once when it is the same.
                let new = match (old.split_once(' '), new.split_once(' ')) {
                    (Some((before, _)), Some((after, number))) if before == after => number.to_string(),
                    _ => new,
                };
                format!("{old} → {new}")
            }
            Some(entry) => shown_version(&entry.version),
            None => shown_version(&app.package.version),
        };
        let action = [AppAction::Update, AppAction::Launch, AppAction::Install][priority as usize];
        let jobs = self.jobs.borrow();
        let job = jobs.get(&app.id);
        let doing = job.map(job_words);
        (
            priority,
            Listing {
                id: app.id.as_str().into(),
                name: app.name.as_str().into(),
                initial: app.name.chars().next().map(String::from).unwrap_or_default().into(),
                tagline: app.tagline.as_str().into(),
                brief: doing.clone().unwrap_or(brief).into(),
                state: doing.unwrap_or(state).into(),
                action,
                installed: installed.is_some(),
                external: installed.is_some_and(|entry| entry.exe.is_absolute()),
                busy: job.is_some(),
                progress: job.map_or(0.0, |job| job.progress),
            },
        )
    }

    /// The apps to show: those of the catalog, and the installed ones it doesn't list — all of them with no catalog
    /// (no connection): an update is shown only when a catalog says there is one.
    fn listed(&self) -> Vec<App> {
        let mut apps: Vec<App> = self.catalog.borrow().as_ref().map(|(catalog, _)| catalog.apps.clone()).unwrap_or_default();
        let ids: Vec<String> = self.recorded.borrow().keys().filter(|id| !apps.iter().any(|app| &app.id == *id)).cloned().collect();
        for id in ids {
            if let Ok(manifest) = install::installed_manifest(&self.root, &id) {
                apps.push(App::from_manifest(manifest));
            }
        }
        apps
    }

    fn find(&self, id: &str) -> Option<App> {
        self.listed().into_iter().find(|app| app.id == id)
    }

    fn refresh(&self, window: &MainWindow) {
        match install::discover(&self.root) {
            Ok(records) => *self.recorded.borrow_mut() = records,
            Err(error) => self.toast(format!("Не удалось прочитать список установленных: {error}"), true),
        }
        let listed = self.listed();
        let mut apps: Vec<_> = listed
            .iter()
            .filter(|app| !window.get_stable_only() || app.package.stable() || self.recorded.borrow().contains_key(&app.id))
            .map(|app| (app.order, self.row(app)))
            .collect();
        apps.sort_by_key(|(order, (priority, _))| (*priority, *order));
        if !self.jobs.borrow().is_empty() {
            // The cards stay where they are while the user may be pressing one after another.
            let shown: Vec<SharedString> = window.get_apps().iter().map(|row| row.id).collect();
            apps.sort_by_key(|(_, (_, row))| shown.iter().position(|id| *id == row.id).unwrap_or(usize::MAX));
        }
        let rows: Vec<_> = apps.into_iter().map(|(_, (_, row))| row).collect();
        window.set_apps(ModelRc::new(VecModel::from(rows)));
        if window.get_page() == Page::Details
            && let Some(app) = listed.iter().find(|app| app.id == window.get_selected().id.as_str())
        {
            self.select(window, app);
        }
    }

    /// An exe the user chose or dropped on the window: the app it is goes on the list from where it lies.
    fn adopt(&self, exe: &Path) {
        let Some(window) = self.ui.upgrade() else { return };
        let known = embedded::manifest(exe).ok();
        if window.get_updating_launcher() || known.is_some_and(|manifest| self.jobs.borrow().contains_key(&manifest.id)) {
            return;
        }
        let manifest = match install::adopt(&self.root, exe) {
            Ok(manifest) => manifest,
            Err(error) => {
                self.toast(format!("Не удалось добавить приложение: {error}"), true);
                return;
            }
        };
        self.refresh(&window);
        let path = self.recorded.borrow().get(&manifest.id).map(|entry| self.root.join(&entry.exe)).unwrap_or_else(|| exe.to_path_buf());
        let registered = if self.native_registration {
            let version = recorded_version(&manifest.version);
            registration::register_at(&self.root, &path, &manifest, &version).err()
        } else {
            None
        };
        match registered {
            Some(error) => self.toast(format!("{} добавлено. Регистрация в Windows: {error}", manifest.name), true),
            None => self.toast(format!("{} добавлено: {}", manifest.name, path.display()), false),
        }
        if let Some(app) = self.find(&manifest.id) {
            self.select(&window, &app);
        }
    }

    /// The app's formats and what is chosen about them. For an installed app the check marks say which program Windows
    /// really opens the files with.
    fn formats_of(&self, app: &App) -> (FormatsOf, FormatsChoice) {
        let manifest = self.is_installed(&app.id).then(|| install::installed_manifest(&self.root, &app.id).ok()).flatten();
        let Some(manifest) = manifest else {
            return (FormatsOf::new(&app.file_types), self.chosen.borrow().get(&app.id).cloned().unwrap_or_default());
        };
        let formats = FormatsOf::new(&manifest.file_types);
        let records = self.recorded.borrow();
        let (off, open_off) = records.get(&app.id).map(|entry| (&entry.formats_off[..], &entry.open_with_off[..])).unwrap_or_default();
        let is_default = |ext: &String| if self.native_registration { registration::is_default(&manifest, ext) } else { !off.contains(ext) };
        let mut choice = FormatsChoice {
            default_on: true,
            default_off: formats.offered.iter().filter(|ext| !is_default(ext)).cloned().collect(),
            open_on: true,
            open_off: formats.others.iter().filter(|ext| open_off.contains(ext) || off.contains(ext)).cloned().collect(),
        };
        // With nothing left the box is off, and switched on again it takes them all.
        if choice.default_off.len() == formats.offered.len() {
            (choice.default_on, choice.default_off) = (false, Vec::new());
        }
        if choice.open_off.len() == formats.others.len() {
            (choice.open_on, choice.open_off) = (false, Vec::new());
        }
        (formats, choice)
    }

    fn show_formats(&self, window: &MainWindow, app: &App) {
        const NAMED: usize = 16;
        let (formats, choice) = self.formats_of(app);
        let names = |all: &[String], off: &[String]| -> SharedString {
            let on: Vec<&str> = all.iter().filter(|ext| !off.contains(ext)).map(String::as_str).collect();
            match on.len() {
                0 => String::new(),
                count if count > NAMED + 1 => format!("{} и ещё {}.", on[..NAMED].join(", "), count - NAMED),
                _ => format!("{}.", on.join(", ")),
            }
            .into()
        };
        window.set_default_on(choice.default_on);
        window.set_default_names(names(&formats.offered, &choice.default_off));
        window.set_formats_held(formats.offered.iter().any(|ext| Self::is_held(&app.id, ext)));
        window.set_open_on(choice.open_on);
        window.set_open_names(names(&formats.others, &choice.open_off));
        let records = self.recorded.borrow();
        let offers = records.get(&app.id).is_some_and(|entry| formats.offered.iter().any(|ext| !entry.formats_off.contains(ext)));
        window.set_default_available(self.native_registration && self.is_installed(&app.id) && offers);
    }

    fn is_installed(&self, id: &str) -> bool {
        self.recorded.borrow().get(id).is_some_and(|entry| self.root.join(&entry.exe).is_file())
    }

    /// The formats may have been given to the app in the settings of Windows meanwhile.
    fn window_returned(&self) {
        let Some(window) = self.ui.upgrade() else { return };
        let id = window.get_selected().id;
        if window.get_page() != Page::Details || !self.native_registration || !self.is_installed(&id) {
            return;
        }
        let Some(app) = self.find(&id) else { return };
        self.show_formats(&window, &app);
        for (index, format) in self.formats.iter().enumerate().filter(|(_, format)| format.held) {
            if !Self::is_held(&id, &format.name) {
                self.formats.set_row_data(index, Format { held: false, on: true, ..format });
            }
        }
    }

    fn is_held(id: &str, ext: &str) -> bool {
        registration::is_held(id, &format!("{id}.exe"), ext)
    }

    /// The formats of a list come out to be chosen; nothing changes until they are accepted.
    fn open_formats(&self, list: FormatList) {
        let Some(app) = self.ui.upgrade().and_then(|window| self.find(&window.get_selected().id)) else { return };
        let (formats, choice) = self.formats_of(&app);
        let (all, off) = match list {
            FormatList::DefaultApp => (formats.offered, choice.default_off),
            FormatList::OpenWith => (formats.others, choice.open_off),
        };
        let held = |name: &String| list == FormatList::DefaultApp && Self::is_held(&app.id, name);
        self.formats.set_vec(all.into_iter().map(|name| Format { on: !off.contains(&name), held: held(&name), name: name.into() }).collect::<Vec<_>>());
    }

    fn mark_formats(&self, change: impl Fn(usize, bool) -> bool) {
        for (index, format) in self.formats.iter().enumerate() {
            let on = change(index, format.on);
            if on != format.on {
                self.formats.set_row_data(index, Format { on, ..format });
            }
        }
    }

    fn accept_formats(&self, list: FormatList) {
        let off: Vec<String> = self.formats.iter().filter(|format| !format.on).map(|format| format.name.to_string()).collect();
        let on = off.len() < self.formats.row_count();
        self.choose_formats(list, on, Some(if on { off } else { Vec::new() }));
    }

    /// Switches a list on or off, or takes what was chosen in it. For an installed app Windows learns of it at once, for
    /// another one when it is installed.
    fn choose_formats(&self, list: FormatList, on: bool, off: Option<Vec<String>>) {
        let Some(window) = self.ui.upgrade() else { return };
        let Some(app) = self.find(&window.get_selected().id) else { return };
        let (formats, mut choice) = self.formats_of(&app);
        let (state, kept) = match list {
            FormatList::DefaultApp => (&mut choice.default_on, &mut choice.default_off),
            FormatList::OpenWith => (&mut choice.open_on, &mut choice.open_off),
        };
        *state = on;
        if let Some(off) = off {
            *kept = off;
        }
        if !self.is_installed(&app.id) {
            self.chosen.borrow_mut().insert(app.id.clone(), choice);
        } else if let Err(error) = self.apply_formats(&app.id, list, &formats, &choice) {
            self.toast(format!("Не удалось изменить форматы: {error}"), true);
        }
        self.show_formats(&window, &app);
    }

    fn apply_formats(&self, id: &str, list: FormatList, formats: &FormatsOf, choice: &FormatsChoice) -> std::io::Result<()> {
        let (mut off, open_off) = choice.turned_off(formats);
        if list == FormatList::OpenWith {
            // What the app offers itself for stays as it was.
            let records = self.recorded.borrow();
            let before = records.get(id).map(|entry| &entry.formats_off[..]).unwrap_or_default();
            off.retain(|ext| !formats.offered.contains(ext));
            off.extend(before.iter().filter(|ext| formats.offered.contains(ext)).cloned());
        }
        install::turn_off_formats(&self.root, id, off, open_off)?;
        *self.recorded.borrow_mut() = install::records(&self.root)?;
        if !self.native_registration {
            return Ok(());
        }
        let manifest = install::installed_manifest(&self.root, id)?;
        {
            let records = self.recorded.borrow();
            let entry = records.get(id).ok_or_else(|| std::io::Error::other("Приложение не установлено"))?;
            registration::register_at(&self.root, &self.root.join(&entry.exe), &manifest, &entry.version)?;
        }
        if list == FormatList::DefaultApp {
            let taken = choice.default_for(formats);
            let given: Vec<String> = formats.offered.iter().filter(|ext| !taken.contains(ext)).cloned().collect();
            registration::give_back(&manifest, &given)?;
            let left = registration::make_default(&manifest, &taken)?;
            if !left.is_empty() {
                self.toast(NOT_TAKEN, true);
            }
        }
        Ok(())
    }

    /// The main button of an app. Before the first install it tells which files the app will offer to open.
    fn primary(self: &Rc<Self>, id: &str) {
        let Some(window) = self.ui.upgrade() else { return };
        let Some(app) = self.find(id) else { return };
        if !self.is_installed(id) && app.file_types.iter().any(|group| !group.extensions.is_empty()) {
            // From the list it begins with everything on; the page shows what was chosen there.
            if window.get_page() != Page::Details {
                self.chosen.borrow_mut().remove(id);
            }
            self.show(&window, &app);
            window.set_formats_picking(false);
            window.set_install_ask(true);
        } else {
            self.action(id, false);
        }
    }

    fn select(&self, window: &MainWindow, app: &App) {
        self.show(window, app);
        window.set_page(Page::Details);
    }

    fn show(&self, window: &MainWindow, app: &App) {
        window.set_selected(self.row(app).1);
        window.set_summary(app.summary.as_str().into());
        let points = |points: &[String]| ModelRc::new(VecModel::from(points.iter().map(SharedString::from).collect::<Vec<_>>()));
        window.set_features(points(&app.features));
        window.set_scenarios(points(&app.scenarios));
        window.set_notes(points(&app.notes));
        self.show_formats(window, app);
        if !window.get_uninstall_only() {
            self.demo.show(window, app);
        }
    }

    fn launch(&self, id: &str) {
        let records = self.recorded.borrow();
        let Some(app) = records.get(id) else { return };
        if let Err(error) = std::process::Command::new(self.root.join(&app.exe)).spawn() {
            self.toast(format!("Не удалось запустить: {error}"), true);
        }
    }

    fn open_folder(&self, id: &str) {
        let records = self.recorded.borrow();
        let Some(folder) = records.get(id).and_then(|app| app.exe.parent()).map(|folder| self.root.join(folder)) else { return };
        if let Err(error) = std::process::Command::new("explorer").arg(&folder).spawn() {
            self.toast(format!("Не удалось открыть папку: {error}"), true);
        }
    }

    fn offer_own_update(&self, window: &MainWindow) {
        let updates = window.global::<Updates>();
        let version = self.catalog.borrow().as_ref().and_then(|(catalog, _)| catalog.silentium.as_ref().map(|release| release.version.clone()));
        let Some(version) = version.filter(|version| catalog::newer(env!("CARGO_PKG_VERSION"), version)) else { return };
        if !self.native_registration || updates.get_state() != UpdateState::None {
            return;
        }
        let refused = Self::refused_file().and_then(|file| std::fs::read_to_string(file).ok()).is_some_and(|known| known.trim() == version);
        updates.set_version(shown_version(&version).into());
        updates.set_state(UpdateState::Available);
        updates.set_offered(!refused);
    }

    /// The version of the launcher itself whose offer was closed: from then on only the button in the header tells of it.
    fn refused_file() -> Option<PathBuf> {
        Some(silentium::apps::data_folder("Launcher")?.join("refused-update.txt"))
    }

    fn refuse_own_update(&self) {
        let source = self.catalog.borrow();
        let version = source.as_ref().and_then(|(catalog, _)| catalog.silentium.as_ref()).map(|release| release.version.as_str());
        if let (Some(version), Some(file)) = (version, Self::refused_file()) {
            let _ = silentium::files::keep(&file, version.as_bytes());
        }
    }

    /// Switches the check at the start of Windows on or off.
    fn follow(self: &Rc<Self>) {
        let Some(window) = self.ui.upgrade() else { return };
        if !self.native_registration {
            return;
        }
        let on = !window.get_following();
        window.set_following(on);
        let (root, current, weak) = (self.root.clone(), self.current_exe.clone(), self.ui.clone());
        std::thread::spawn(move || {
            let done = if on { follow::on(&root, &current) } else { registration::unfollow_updates() };
            if let Err(error) = done {
                let _ = weak.upgrade_in_event_loop(move |window| {
                    window.set_following(!on);
                    window.invoke_told(format!("Не получилось: {error}").into());
                });
            }
        });
    }

    /// Replaces this file with the new version of the catalog and starts it.
    fn update_launcher(&self) {
        let Some(window) = self.ui.upgrade() else { return };
        if window.get_updating_launcher() {
            return;
        }
        // It ends with a restart.
        if !self.jobs.borrow().is_empty() {
            self.toast(WAIT, false);
            return;
        }
        let source = self.catalog.borrow();
        let Some(release) = source.as_ref().and_then(|(catalog, _)| catalog.silentium.clone()) else { return };
        let (root, current) = (self.root.clone(), self.current_exe.clone());
        let weak = window.as_weak();
        window.set_updating_launcher(true);
        let updates = window.global::<Updates>();
        updates.set_progress(0.0);
        updates.set_state(UpdateState::Loading);
        updates.set_offered(true);
        std::thread::spawn(move || {
            let bar = weak.clone();
            let progress = move |part: f32| {
                let _ = bar.upgrade_in_event_loop(move |window| window.global::<Updates>().set_progress(part));
            };
            let result = install::update_self(&root, None, &release, &current, &progress, |exe| {
                std::process::Command::new(exe).arg("--after-update").spawn().map(drop)
            });
            let _ = weak.upgrade_in_event_loop(move |window| {
                window.set_updating_launcher(false);
                match result {
                    Ok(()) => {
                        let _ = window.hide();
                    }
                    Err(error) => {
                        let updates = window.global::<Updates>();
                        updates.set_problem(error.to_string().into());
                        updates.set_state(UpdateState::Failed);
                    }
                }
            });
        });
    }

    fn action(self: &Rc<Self>, id: &str, remove: bool) {
        let Some(window) = self.ui.upgrade() else { return };
        if window.get_updating_launcher() || self.jobs.borrow().contains_key(id) {
            return;
        }
        let Some(app) = self.find(id) else { return };
        if !remove && self.row(&app).0 == 1 {
            self.launch(id);
            return;
        }
        let (catalog, base) = match &*self.catalog.borrow() {
            Some((catalog, base)) => (Some(catalog.clone()), base.clone()),
            None => (None, None),
        };
        if !remove && catalog.is_none() {
            return;
        }
        let external = self.recorded.borrow().get(id).is_some_and(|entry| entry.exe.is_absolute());
        let root = self.root.clone();
        let (native_registration, current) = (self.native_registration, self.current_exe.clone());
        let name = app.name.clone();
        // An update leaves the formats as they are.
        let choice = (!remove && !self.is_installed(id)).then(|| self.chosen.borrow_mut().remove(id).unwrap_or_default());
        let (send, news) = std::sync::mpsc::channel();
        // Nothing else is being put there: with the last app the rest may go too.
        let alone = self.jobs.borrow().is_empty();
        let job = Job { name, remove, update: self.is_installed(id), progress: if remove || base.is_some() { -1.0 } else { 0.0 }, news };
        self.jobs.borrow_mut().insert(id.to_string(), job);
        self.show_job(&window, id);
        std::thread::spawn(move || {
            let result = (|| {
                if remove && external {
                    let manifest = install::installed_manifest(&root, &app.id);
                    install::forget(&root, &app.id)?;
                    let error = native_registration.then(|| manifest.and_then(|manifest| registration::unregister(&manifest)).err()).flatten();
                    return Ok(error);
                }
                if remove {
                    let registration = native_registration.then(|| install::installed_manifest(&root, &app.id));
                    install::uninstall(&root, &app)?;
                    let error = registration.and_then(|manifest| manifest.and_then(|manifest| registration::unregister(&manifest)).err());
                    if native_registration && alone {
                        if install::records(&root).is_ok_and(|records| records.is_empty()) {
                            // The start with Windows is of the copy that goes now.
                            let _ = registration::unfollow_updates();
                        }
                        let _ = install::retire_service_copy(&root, &current);
                    }
                    return Ok(error);
                }
                let catalog = catalog.ok_or_else(|| std::io::Error::other("Каталог недоступен"))?;
                install::apply(&root, base.as_deref(), &catalog, &app, &|part| {
                    let _ = send.send(News::Progress(part));
                })?;
                let manifest = install::installed_manifest(&root, &app.id)?;
                let formats = FormatsOf::new(&manifest.file_types);
                if let Some(choice) = &choice {
                    let (off, open_off) = choice.turned_off(&formats);
                    install::turn_off_formats(&root, &app.id, off, open_off)?;
                }
                if !native_registration {
                    return Ok(None);
                }
                let registered = install::place_service_copy(&root, &current, env!("CARGO_PKG_VERSION")).and_then(|()| {
                    silentium::install_self::warm_up(&root.join(&manifest.name).join(&manifest.exe), "--warm-up");
                    // Apps share some formats: their records change one app at a time.
                    static WINDOWS: Mutex<()> = Mutex::new(());
                    let _turn = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
                    registration::register(&root, &manifest, &recorded_version(&app.package.version))?;
                    registration::make_default(&manifest, &choice.map(|choice| choice.default_for(&formats)).unwrap_or_default())
                });
                Ok(match registered {
                    Ok(left) if left.is_empty() => None,
                    Ok(_) => Some(std::io::Error::other(NOT_TAKEN)),
                    Err(error) => Some(std::io::Error::other(format!("Регистрация в Windows: {error}"))),
                })
            })();
            let _ = send.send(News::Done(result));
        });
        let owner = Rc::downgrade(self);
        self.jobs_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            if let Some(launcher) = owner.upgrade() {
                launcher.hear_jobs();
            }
        });
    }

    /// Takes what the jobs told since the last time.
    fn hear_jobs(&self) {
        let Some(window) = self.ui.upgrade() else { return };
        let (mut moved, mut done) = (Vec::new(), Vec::new());
        for (id, job) in self.jobs.borrow_mut().iter_mut() {
            loop {
                match job.news.try_recv() {
                    Ok(News::Progress(part)) => {
                        job.progress = part;
                        moved.push(id.clone());
                    }
                    Ok(News::Done(result)) => {
                        done.push((id.clone(), result));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done.push((id.clone(), Err(std::io::Error::other("Операция прервана"))));
                        break;
                    }
                }
            }
        }
        for id in moved {
            self.show_job(&window, &id);
        }
        if done.is_empty() {
            return;
        }
        for (id, result) in done {
            let Some(Job { name, remove, .. }) = self.jobs.borrow_mut().remove(&id) else { continue };
            if remove && window.get_uninstall_only() && matches!(result, Ok(None)) {
                let _ = window.hide();
                return;
            }
            self.tell_end(&window, match result {
                Ok(Some(error)) if remove => format!("{name} удалено. Записи Windows: {error}"),
                Ok(Some(error)) => format!("{name} установлено. {error}"),
                Ok(None) if remove => format!("{name} удалено"),
                Ok(None) => format!("{name} готово к запуску"),
                Err(error) => format!("{name}: не получилось. {error}"),
            });
        }
        if self.jobs.borrow().is_empty() {
            self.jobs_timer.stop();
        }
        self.refresh(&window);
    }

    /// The window stays until everything is in its place.
    fn may_close(&self) -> bool {
        let free = self.jobs.borrow().is_empty() && !self.ui.upgrade().is_some_and(|window| window.get_updating_launcher());
        if !free {
            self.toast(WAIT, false);
        }
        free
    }

    /// How far a job is, on its card and on the page of the app.
    fn show_job(&self, window: &MainWindow, id: &str) {
        let jobs = self.jobs.borrow();
        let Some(job) = jobs.get(id) else { return };
        put_job(window, id, job.progress, &job_words(job));
    }

    /// One message for the jobs that end while it is on the screen: none covers another.
    fn tell_end(&self, window: &MainWindow, text: String) {
        let mut ended = if window.get_toast_shown() { self.ended.take() } else { Vec::new() };
        ended.push(text);
        self.toast(ended.join("\n"), true);
        self.ended.replace(ended);
    }
}

fn job_words(job: &Job) -> String {
    match job {
        Job { remove: true, .. } => "Удаление…".into(),
        Job { progress, .. } if *progress >= 0.0 => loading_words(*progress),
        Job { update: true, .. } => "Обновление…".into(),
        _ => "Установка…".into(),
    }
}

fn loading_words(part: f32) -> String {
    format!("Загрузка · {:.0} %", part * 100.0)
}

fn put_job(window: &MainWindow, id: &str, progress: f32, words: &str) {
    let busy = |row: Listing| Listing { busy: true, progress, brief: words.into(), state: words.into(), ..row };
    let rows = window.get_apps();
    if let Some((index, row)) = rows.iter().enumerate().find(|(_, row)| row.id == id) {
        rows.set_row_data(index, busy(row));
    }
    let selected = window.get_selected();
    if selected.id == id {
        window.set_selected(busy(selected));
    }
}

/// Windows gives some formats only by its own settings.
const NOT_TAKEN: &str = "Часть форматов можно назначить только вручную, на странице приложения";
const WAIT: &str = "Дождитесь окончания установки";

/// `--show-update`: how an update of the launcher and of two apps looks. Nothing is downloaded; it begins again and again.
#[cfg(feature = "dev")]
fn show_update(launcher: &Rc<Launcher>, window: &MainWindow) {
    let (owner, begun, was) = (Rc::downgrade(launcher), std::time::Instant::now(), Cell::new(false));
    let cards = Timer::default();
    cards.start(TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(launcher) = owner.upgrade() else { return };
        let Some(window) = launcher.ui.upgrade() else { return };
        let time = begun.elapsed().as_secs_f32() % 14.0;
        let on = time < 11.0;
        for (id, speed, end) in [("vision", 8.0, "Обновление…"), ("scriptora", 5.0, "Установка…")] {
            let part = time / speed;
            if on && part < 1.0 {
                put_job(&window, id, part, &loading_words(part));
            } else if on {
                put_job(&window, id, -1.0, end);
            }
        }
        if was.replace(on) && !on {
            launcher.refresh(&window);
        }
    });
    std::mem::forget(cards);
    fn offer(window: &MainWindow) {
        let updates = window.global::<Updates>();
        updates.set_version("Rubedo 9.9.9".into());
        updates.set_state(UpdateState::Available);
    }
    offer(window);
    window.global::<Updates>().set_offered(true);
    window.global::<Updates>().on_dismissed(|| {});
    let (weak, timer) = (window.as_weak(), Rc::new(Timer::default()));
    window.global::<Updates>().on_accepted(move || {
        let Some(window) = weak.upgrade() else { return };
        let updates = window.global::<Updates>();
        updates.set_progress(0.0);
        updates.set_state(UpdateState::Loading);
        updates.set_offered(true);
        let (weak, begun) = (weak.clone(), std::time::Instant::now());
        let own = Rc::downgrade(&timer);
        timer.start(TimerMode::Repeated, Duration::from_millis(80), move || {
            let (Some(window), Some(timer)) = (weak.upgrade(), own.upgrade()) else { return };
            let updates = window.global::<Updates>();
            let time = begun.elapsed().as_secs_f32();
            // As a download goes: not evenly. At the end the file is put in its place.
            updates.set_progress((time / 8.0 + (time * 1.9).sin() * 0.025).clamp(0.0, 1.0));
            if time > 9.5 {
                updates.set_offered(false);
                if time > 10.0 {
                    updates.set_state(UpdateState::None);
                }
                if time > 11.5 {
                    timer.stop();
                    offer(&window);
                }
            }
        });
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Puts the app in Programs\Silentium (a download, `--install-dev`) or removes it (`--uninstall-self`).
    silentium::install_self::on_start(include_str!("../silentium.toml"));
    let mut args = std::env::args_os().skip(1);
    let mut source = None;
    let mut root = None;
    let mut uninstall = None;
    let mut after_update = false;
    let mut check_updates = false;
    while let Some(arg) = args.next() {
        if arg == "--catalog" {
            source = Some(PathBuf::from(args.next().ok_or("--catalog <путь>")?));
        } else if arg == "--install-root" {
            root = Some(PathBuf::from(args.next().ok_or("--install-root <папка>")?));
        } else if arg == "--uninstall" {
            uninstall = Some(
                args.next()
                    .and_then(|value| value.into_string().ok())
                    .filter(|id| catalog::valid_id(id))
                    .ok_or("--uninstall <идентификатор>")?,
            );
        } else if arg == "--after-update" {
            after_update = true;
        } else if arg == "--check-updates" {
            check_updates = true;
        } else if cfg!(feature = "dev") && arg == "--release-json" {
            #[cfg(feature = "dev")]
            return Ok(remote::write_release(&args.map(PathBuf::from).collect::<Vec<_>>())?);
        } else if cfg!(feature = "dev") && arg == "--demo-frames" {
            // The pictures of a scene for the README of its app.
            #[cfg(feature = "dev")]
            return Ok(demo::frames(
                Path::new(&args.next().ok_or("--demo-frames <demo.slint> <папка>")?),
                Path::new(&args.next().ok_or("--demo-frames <demo.slint> <папка>")?),
            )?);
        }
    }
    // Another install folder: no records in Windows (they would point at a test folder). The development build runs
    // installed (`--install-dev`) and registers like a normal one.
    let native_registration = root.is_none();
    let root = root.or_else(silentium::apps::install_root).ok_or("Недоступна папка установки")?;
    if check_updates {
        follow::check(&root);
        return Ok(());
    }
    let current_exe = std::env::current_exe()?;
    if after_update {
        // The replaced file is free once the old process has ended.
        let current = current_exe.clone();
        std::thread::spawn(move || {
            for _ in 0..10 {
                if install::clear_old_launcher(&current).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
    if native_registration && uninstall.is_none() && (registration::follows_updates() || install::records(&root).is_ok_and(|records| !records.is_empty())) {
        // A newer launcher takes the place of the service copy that Windows calls to remove apps.
        let (root, current) = (root.clone(), current_exe.clone());
        std::thread::spawn(move || {
            let _ = install::place_service_copy(&root, &current, env!("CARGO_PKG_VERSION"));
            // Apps whose records in Windows are gone get them back.
            for (id, app) in install::records(&root).unwrap_or_default() {
                if let Ok(manifest) = install::installed_manifest(&root, &id) {
                    let _ = silentium::install_self::keep_registered(&root, &manifest, &root.join(&app.exe));
                }
            }
        });
    }
    #[cfg(feature = "dev")]
    let snapshot = headless::from_env();
    let window = MainWindow::new()?;
    let mover = Rc::new(landscape::connect(&window));
    // The debug panel: hills and clouds drawn by formulas instead of the svg files.
    let landscape_values = |window: &MainWindow, values: &[(String, String)]| {
        let prepared = !values.iter().any(|(key, value)| key == "landscape" && value == "drawn");
        window.global::<Landscape>().set_prepared(prepared);
    };
    let _look = app_theme::AppTheme::install(&window, APP_NAME, None, Some((r"..\..\tests\theme.ini", Box::new(landscape_values))));
    #[cfg(feature = "dev")]
    let snapshot = snapshot.map(|(mut headless, out)| {
        let mover = mover.clone();
        headless.on_move(move |at| mover.mouse(Some(at)));
        (headless, out)
    });
    window.global::<Updates>().set_current(shown_version(env!("CARGO_PKG_VERSION")).into());
    window.set_testing(cfg!(feature = "dev"));
    window.set_following(native_registration && registration::follows_updates());
    let weak = window.as_weak();
    let keeper = silentium::window::Keeper::install(window.window(), "Launcher", move |event: &WindowEvent| {
        let Some(window) = weak.upgrade() else { return };
        match event {
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => window.global::<Theme>().set_scale_factor(*scale_factor as f32),
            WindowEvent::DroppedFile(path) => {
                window.set_drop_hover(false);
                let path: SharedString = path.to_string_lossy().as_ref().into();
                // After the event: the handler may change the window.
                let weak = window.as_weak();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(window) = weak.upgrade() {
                        window.invoke_file_dropped(path.clone());
                    }
                });
            }
            WindowEvent::CursorMoved { position, .. } => {
                let at = position.to_logical::<f32>(window.window().scale_factor() as f64);
                mover.mouse(Some(slint::LogicalPosition::new(at.x, at.y)));
            }
            WindowEvent::CursorLeft { .. } => mover.mouse(None),
            WindowEvent::Focused(true) => {
                let weak = window.as_weak();
                Timer::single_shot(Duration::ZERO, move || {
                    if let Some(window) = weak.upgrade() {
                        window.invoke_window_returned();
                    }
                });
            }
            WindowEvent::HoveredFile(_) => window.set_drop_hover(true),
            WindowEvent::HoveredFileCancelled => window.set_drop_hover(false),
            _ => {}
        }
    });
    let launcher = Rc::new(Launcher {
        ui: window.as_weak(),
        root,
        current_exe,
        catalog: RefCell::default(),
        recorded: RefCell::default(),
        jobs: RefCell::default(),
        jobs_timer: Timer::default(),
        ended: RefCell::default(),
        catalog_task: Timer::default(),
        catalog_period: Timer::default(),
        toast_timer: Timer::default(),
        formats: Rc::default(),
        chosen: RefCell::default(),
        online: Cell::new(source.is_none() && uninstall.is_none()),
        native_registration,
        demo: Rc::default(),
    });
    let owner = launcher.clone();
    window.on_demo_changed(move || {
        if let Some(window) = owner.ui.upgrade() {
            owner.demo.changed(&window);
        }
    });
    let owner = launcher.clone();
    window.on_demo_read(move |key, text| {
        // The page has come out first: reading a scene takes a moment.
        let owner = owner.clone();
        Timer::single_shot(Duration::from_millis(300), move || {
            if let Some(window) = owner.ui.upgrade() {
                owner.demo.read(&window, &key, &text);
            }
        });
    });
    let owner = launcher.clone();
    window.on_follow(move || owner.follow());
    let owner = launcher.clone();
    window.on_told(move |text| owner.toast(text, true));
    let weak = window.as_weak();
    window.on_minimize_window(move || {
        if let Some(window) = weak.upgrade() {
            window.window().set_minimized(true);
        }
    });
    let owner = launcher.clone();
    window.on_close_window(move || {
        if owner.may_close()
            && let Some(window) = owner.ui.upgrade()
        {
            let _ = window.hide();
        }
    });
    let owner = launcher.clone();
    window.on_window_returned(move || owner.window_returned());
    let owner = launcher.clone();
    window.on_set_default(move || {
        if let Some(window) = owner.ui.upgrade() {
            let id = window.get_selected().id;
            if catalog::valid_id(&id)
                && let Err(error) = registration::default_settings(&id)
            {
                owner.toast(error.to_string(), true);
            }
        }
    });
    let owner = launcher.clone();
    window.on_open_folder(move || {
        if let Some(window) = owner.ui.upgrade() {
            owner.open_folder(&window.get_selected().id);
        }
    });
    let owner = launcher.clone();
    window.global::<Updates>().on_accepted(move || owner.update_launcher());
    let owner = launcher.clone();
    window.global::<Updates>().on_dismissed(move || owner.refuse_own_update());
    #[cfg(feature = "dev")]
    if std::env::args().any(|arg| arg == "--show-update") {
        show_update(&launcher, &window);
        launcher.toast(format!("Vision установлено. {NOT_TAKEN}"), true);
    }
    let owner = launcher.clone();
    window.on_pick_catalog(move || {
        let Some(window) = owner.ui.upgrade() else { return };
        match silentium::file_dialog::open(window.window()) {
            Ok(Some(path)) => owner.open(&path),
            Ok(None) => {}
            Err(error) => owner.toast(error.to_string(), true),
        }
    });
    let owner = launcher.clone();
    window.on_select_app(move |id| {
        if let Some(window) = owner.ui.upgrade()
            && let Some(app) = owner.find(&id)
        {
            owner.select(&window, &app);
        }
    });
    let owner = launcher.clone();
    window.on_locate(move || {
        let Some(window) = owner.ui.upgrade() else { return };
        match silentium::file_dialog::open(window.window()) {
            Ok(Some(path)) => owner.adopt(&path),
            Ok(None) => {}
            Err(error) => owner.toast(error.to_string(), true),
        }
    });
    let owner = launcher.clone();
    window.on_file_dropped(move |path| owner.adopt(Path::new(path.as_str())));
    let owner = launcher.clone();
    window.on_primary(move |id| owner.primary(&id));
    let owner = launcher.clone();
    window.on_install(move || {
        if let Some(window) = owner.ui.upgrade() {
            owner.action(&window.get_selected().id, false);
        }
    });
    window.set_formats(ModelRc::from(launcher.formats.clone()));
    let owner = launcher.clone();
    window.on_format_toggled(move |index| owner.mark_formats(|at, on| on != (at == index as usize)));
    let owner = launcher.clone();
    window.on_formats_all(move |on| owner.mark_formats(|_, _| on));
    let owner = launcher.clone();
    window.on_formats_opened(move |list| owner.open_formats(list));
    let owner = launcher.clone();
    window.on_formats_accepted(move |list| owner.accept_formats(list));
    let owner = launcher.clone();
    window.on_formats_switched(move |list, on| owner.choose_formats(list, on, None));
    let owner = launcher.clone();
    window.on_uninstall(move || {
        if let Some(window) = owner.ui.upgrade() {
            owner.action(&window.get_selected().id, true);
        }
    });
    let owner = launcher.clone();
    window.on_filter_changed(move || {
        if let Some(window) = owner.ui.upgrade() {
            owner.refresh(&window);
        }
    });
    let owner = launcher.clone();
    window.window().on_close_requested(move || {
        if owner.may_close() { slint::CloseRequestResponse::HideWindow } else { slint::CloseRequestResponse::KeepWindowShown }
    });
    if let Some(id) = uninstall {
        match install::installed_manifest(&launcher.root, &id) {
            Ok(manifest) => {
                let app = App::from_manifest(manifest);
                *launcher.recorded.borrow_mut() = install::records(&launcher.root)?;
                launcher.select(&window, &app);
                *launcher.catalog.borrow_mut() = Some((
                    Arc::new(Catalog { schema: 1, apps: vec![app], components: Vec::new(), silentium: None }),
                    None,
                ));
                window.set_uninstall_only(true);
                window.set_confirm(true);
            }
            Err(error) => launcher.toast(error.to_string(), true),
        }
    } else if let Some(source) = source {
        launcher.open(&source);
    } else {
        // The installed apps come at once, without the network; the catalog adds to them when it answers.
        launcher.refresh(&window);
        launcher.refresh_remote();
        let owner = Rc::downgrade(&launcher);
        launcher.catalog_period.start(TimerMode::Repeated, Duration::from_secs(6 * 3600), move || {
            if let Some(launcher) = owner.upgrade() {
                launcher.refresh_remote();
            }
        });
    }
    #[cfg(feature = "dev")]
    if let Some((mut headless, out)) = snapshot {
        window.show()?;
        headless.play(&out)?;
        return Ok(());
    }
    window.run()?;
    keeper.save(window.window());
    Ok(())
}
