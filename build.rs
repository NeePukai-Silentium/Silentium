#[path = "core/src/build.rs"]
mod core_build;
#[path = "core/src/icon_resource.rs"]
mod icon_resource;

fn main() {
    icon_resource::embed_app(Some(std::path::Path::new("assets/app.ico")), Some(std::path::Path::new("silentium.toml")));
    core_build::embed_font(std::path::Path::new("core"));
    // The scene of an app is set into its page (ui/demo.slint).
    // SAFETY: the build script has one thread.
    unsafe { std::env::set_var("SLINT_ENABLE_EXPERIMENTAL_FEATURES", "component-container") };
    let config = slint_build::CompilerConfiguration::new().with_edition((1, 19));
    slint_build::compile_with_config("ui/main.slint", config).expect("compile application UI");
}
