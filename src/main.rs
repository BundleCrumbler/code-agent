#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod assets;
mod config;
mod ollama;
mod tools;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Code Helper")
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([720.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Code Helper",
        options,
        Box::new(|cc| Ok(Box::new(app::CodeHelperApp::new(cc)))),
    )
}
