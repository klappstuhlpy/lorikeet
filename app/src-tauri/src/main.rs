#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Started again as administrator to add or remove the display driver.
    if let Some(arg) = std::env::args().nth(1) {
        if let Some(code) = app_lib::driver_command(&arg) {
            std::process::exit(code);
        }
    }
    app_lib::shell::run()
}
