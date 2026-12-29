#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    fx_app::run(std::env::args_os().skip(1).collect());
}
