fn main() {
    // `--features live-preview`: the app loads app.slint at runtime and reloads it on save.
    if std::env::var_os("CARGO_FEATURE_LIVE_PREVIEW").is_some() {
        std::env::set_var("SLINT_LIVE_PREVIEW", "1");
    }
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("app.slint", config).expect("app.slint compiles");
}
