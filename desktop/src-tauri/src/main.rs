// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // MCP サーバーとして起動（ウィンドウなし）。single-instance より前に分岐するので、
    // 実行中のアプリ本体へ転送されない。
    if std::env::args().skip(1).any(|a| a == "--mcp") {
        std::process::exit(shirube_filer_lib::run_mcp());
    }
    shirube_filer_lib::run()
}
