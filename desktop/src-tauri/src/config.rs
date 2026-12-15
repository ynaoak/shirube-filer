use std::path::PathBuf;

/// Returns the shirube-filer config directory.
/// Windows: %APPDATA%/shirube-filer
/// others:  $HOME/.config/shirube-filer (falls back to temp dir)
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    #[cfg(not(windows))]
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("shirube-filer")
}

/// Returns the shirube-filer cache directory (regenerable data such as thumbnails).
/// Kept separate from `config_dir()` so OS cache cleanup / backups treat it as cache.
/// Windows: %LOCALAPPDATA%/shirube-filer/cache (falls back to config_dir()/cache)
/// macOS:   $HOME/Library/Caches/shirube-filer
/// Linux:   $XDG_CACHE_HOME/shirube-filer, else $HOME/.cache/shirube-filer
/// otherwise: temp dir/shirube-filer-cache
pub fn cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        match std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            Some(v) => PathBuf::from(v).join("shirube-filer").join("cache"),
            None => config_dir().join("cache"),
        }
    }
    #[cfg(target_os = "macos")]
    {
        match std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            Some(v) => PathBuf::from(v)
                .join("Library")
                .join("Caches")
                .join("shirube-filer"),
            None => std::env::temp_dir().join("shirube-filer-cache"),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // XDG Base Directory: $XDG_CACHE_HOME は絶対パスのときだけ有効（相対パスは無視する）。
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            return xdg.join("shirube-filer");
        }
        match std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            Some(v) => PathBuf::from(v).join(".cache").join("shirube-filer"),
            None => std::env::temp_dir().join("shirube-filer-cache"),
        }
    }
}

/// Returns the addons directory inside the config dir.
pub fn addons_dir() -> PathBuf {
    config_dir().join("addons")
}

/// Build a path by joining `base` with `untrusted`, rejecting any component
/// that would escape `base` (ParentDir / RootDir / Prefix).
/// Returns `None` if the untrusted path tries to escape.
pub fn safe_join(base: &std::path::Path, untrusted: &std::path::Path) -> Option<PathBuf> {
    let mut result = base.to_path_buf();
    for component in untrusted.components() {
        match component {
            std::path::Component::Normal(c) => result.push(c),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    Some(result)
}
