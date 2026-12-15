//! AI 整理（フォルダ整理案）のコア。データ型と、名前・行き先の安全検証。

pub mod commands;
pub mod content_tools;
pub mod dispatch;
pub mod inbox;
pub mod mcp_core;
pub mod mcp_server;
pub mod model;
pub mod read_tools;
pub mod rules;
pub mod session;
pub mod settings;
pub mod validate;

/// 設定ファイル名（`config_dir()` 直下）。MCP サーバーも同じ値を使う。
pub const AI_SETTINGS_FILE: &str = "ai.json";
/// 整理案の受け取り箱（`config_dir()` 直下のディレクトリ名）。
pub const INBOX_DIR: &str = "organize-inbox";
