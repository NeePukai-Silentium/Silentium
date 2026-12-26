//! The scene on an app's page: what people do with the app, told with a few plain shapes. The scene is `demo.slint` of
//! the app's own repository, so it changes with the app and not with the launcher. It is made only of `demo-kit.slint`,
//! which is built in, and can't read files or call anything. When it can't be shown, the page does without it.

use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use slint::{Brush, Color, ComponentHandle};
use slint_interpreter::{Compiler, ComponentDefinition, ComponentInstance, Value};

use crate::catalog::App;
use crate::{MainWindow, Theme, remote};

const KIT: &str = include_str!("../demo-kit.slint");
/// The scene in a frame of its own, with its clock.
const PLAYER: &str = r#"
import { Look } from "demo-kit.slint";
import { Demo } from "demo.slint";
export { Look }
// A window: only that gets the size of the place it is embedded in.
export component Player inherits Window {
    background: transparent;
    property <duration> last;
    changed width => { Look.u = root.width / 800px; }
    init => { Look.u = root.width / 800px; }
    demo := Demo { width: parent.width; height: parent.height; }
    Timer {
        interval: 16ms;
        running: Look.playing;
        triggered => {
            let now = animation-tick();
            Look.time = mod(Look.time + clamp((now - root.last) / 1s, 0, 0.05), demo.seconds);
            root.last = now;
        }
    }
}
"#;

type Loaded = Pin<Box<dyn Future<Output = Option<std::io::Result<String>>>>>;

/// Everything is at hand, so the compiler never waits.
fn at_once<T>(work: impl Future<Output = T>) -> Option<T> {
    match pin!(work).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(done) => Some(done),
        Poll::Pending => None,
    }
}

pub fn compile(scene: String) -> Option<ComponentDefinition> {
    compile_as(scene, PLAYER, "Player")
}

fn compile_as(scene: String, around: &str, name: &str) -> Option<ComponentDefinition> {
    let mut compiler = Compiler::default();
    compiler.set_style("fluent".into());
    compiler.set_file_loader(move |path: &Path| -> Loaded {
        let text = match path.file_name().and_then(|name| name.to_str()) {
            Some("demo-kit.slint") => Ok(KIT.to_string()),
            Some("demo.slint") => Ok(scene.clone()),
            _ => Err(std::io::Error::other("Сцене доступен только demo-kit.slint")),
        };
        Box::pin(std::future::ready(Some(text)))
    });
    let result = at_once(compiler.build_from_source(around.into(), "stage.slint".into()))?;
    if cfg!(feature = "dev") {
        for problem in result.diagnostics() {
            eprintln!("{problem}");
        }
    }
    result.component(name)
}

/// Gives the scene the colors of the window.
pub fn dress(scene: &ComponentInstance, window: &MainWindow) {
    let theme = window.global::<Theme>();
    let colors = theme.get_color();
    let paint = |name: &str, color: Color| {
        let _ = scene.set_global_property("Look", name, Value::Brush(Brush::from(color)));
    };
    paint("bg", colors.bg);
    paint("surface", colors.surface);
    paint("hover", colors.surface_hover);
    paint("active", colors.surface_active);
    paint("border", colors.border);
    paint("ink", colors.text);
    paint("muted", colors.text_muted);
    paint("accent", theme.get_accent());
    paint("accent-ink", theme.get_accent_text());
    let _ = scene.set_global_property("Look", "font", Value::String(theme.get_font_family()));
}

#[derive(Default)]
pub struct Demo {
    /// Of which app and version the scene is.
    shown: RefCell<String>,
    scene: Rc<RefCell<Option<slint_interpreter::Weak<ComponentInstance>>>>,
}

impl Demo {
    /// The page of this app is open.
    pub fn show(self: &Rc<Self>, window: &MainWindow, app: &App) {
        let key = format!("{} {}", app.id, app.package.version);
        if *self.shown.borrow() == key {
            return;
        }
        self.shown.replace(key.clone());
        self.scene.take();
        window.set_demo_ready(false);
        window.set_demo(Default::default());
        let own = crate::silentium::config::dev_file(&format!(r"..\..\..\_{}\public\demo.slint", app.name));
        let here = own.map_or_else(|| remote::kept_demo(app), |file| std::fs::read_to_string(file).ok());
        // Its place is taken at once; an app with no scene, or with a draft of one, has none.
        let scene = here.as_ref().is_some_and(|text| text.contains("inherits Stage"));
        window.set_demo_expected(scene);
        if here.is_some() && !scene {
            return;
        }
        let (weak, app) = (window.as_weak(), app.clone());
        std::thread::spawn(move || {
            let Some(text) = here.or_else(|| remote::demo(&app).ok()) else { return };
            let _ = weak.upgrade_in_event_loop(move |window| window.invoke_demo_read(key.into(), text.into()));
        });
    }

    /// The text of a scene has come; the user may have gone to another app meanwhile.
    pub fn read(&self, window: &MainWindow, key: &str, text: &str) {
        if *self.shown.borrow() != key {
            return;
        }
        let definition = compile(text.to_string());
        window.set_demo_expected(definition.is_some());
        let Some(definition) = definition else { return };
        let (scene, weak) = (self.scene.clone(), window.as_weak());
        #[allow(deprecated)]
        window.set_demo(slint::ComponentFactory::new(move |place| {
            let made = definition.create_embedded(place).ok()?;
            if let Some(window) = weak.upgrade() {
                dress(&made, &window);
                let _ = made.set_global_property("Look", "playing", Value::Bool(window.get_demo_playing()));
            }
            scene.replace(Some(made.as_weak()));
            Some(made)
        }));
        window.set_demo_ready(true);
    }

    /// The theme has changed, or the scene goes on or stands still.
    pub fn changed(&self, window: &MainWindow) {
        let Some(scene) = self.scene.borrow().as_ref().and_then(|scene| scene.upgrade()) else { return };
        dress(&scene, window);
        let _ = scene.set_global_property("Look", "playing", Value::Bool(window.get_demo_playing()));
    }
}

/// Draws the scene frame by frame into numbered pictures, 800 × 450, 20 a second.
#[cfg(feature = "dev")]
pub fn frames(scene: &Path, folder: &Path) -> std::io::Result<()> {
    const EACH: f32 = 0.05;
    let window = crate::headless::install(800, 450).map_err(std::io::Error::other)?;
    let definition = compile_as(std::fs::read_to_string(scene)?, SHOT, "Shot").ok_or_else(|| std::io::Error::other("Сцена не читается"))?;
    let shot = definition.create().map_err(std::io::Error::other)?;
    shot.show().map_err(std::io::Error::other)?;
    let Ok(Value::Number(seconds)) = shot.get_property("seconds") else { return Err(std::io::Error::other("Нет длины сцены")) };
    std::fs::create_dir_all(folder)?;
    for index in 0..(seconds as f32 / EACH) as usize {
        let _ = shot.set_global_property("Look", "time", Value::Number(f64::from(index as f32 * EACH)));
        slint::platform::update_timers_and_animations();
        window.capture(&folder.join(format!("{index:04}.png"))).map_err(std::io::Error::other)?;
    }
    Ok(())
}

#[cfg(feature = "dev")]
const SHOT: &str = r#"
import { Look } from "demo-kit.slint";
import { Demo } from "demo.slint";
export { Look }
export component Shot inherits Window {
    background: Look.bg;
    width: 800px;
    height: 450px;
    out property <float> seconds: demo.seconds;
    demo := Demo { width: parent.width; height: parent.height; }
}
"#;
