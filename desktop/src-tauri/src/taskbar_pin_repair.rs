//! 更新後に消えるタスクバー / スタートのピン留めアイコンを起動時に直す（Windows）。
//!
//! 以前の MSI はスタートメニューのショートカットのアイコンに
//! `C:\Windows\Installer\{ProductCode}\ProductIcon` を指定していた。ProductCode は
//! リリースごとに変わり、旧フォルダは更新で消える。ピン留めはショートカットの複製なので
//! 古いパスを指したまま残り、アイコンが空白になる。
//! 対象は現在の exe を指し、かつアイコンがこの形式のピン留めだけで、他には触れない。
//! 更新直後は旧ファイルの削除が保留中のことがあるため、存在の有無は見ない。

/// アイコンの場所が MSI の ProductIcon（`…\Installer\{GUID}\ProductIcon`）か。
#[cfg(any(windows, test))]
fn is_msi_product_icon(location: &str) -> bool {
    let lower = location.to_ascii_lowercase();
    let Some(rest) = lower.strip_suffix(r"\producticon") else {
        return false;
    };
    let Some((parent, folder)) = rest.rsplit_once('\\') else {
        return false;
    };
    parent.ends_with(r"\installer") && is_braced_guid(folder)
}

/// `{8-4-4-4-12}` 形式の16進 GUID か。
#[cfg(any(windows, test))]
fn is_braced_guid(s: &str) -> bool {
    let Some(inner) = s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    inner.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && inner.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
}

/// ショートカットのリンク先が現在の exe か（大文字小文字と `\\?\` の有無は無視）。
#[cfg(any(windows, test))]
fn is_same_exe(target: &str, exe: &str) -> bool {
    fn normalize(path: &str) -> String {
        path.strip_prefix(r"\\?\").unwrap_or(path).to_lowercase()
    }
    !target.is_empty() && normalize(target) == normalize(exe)
}

/// ピン留めのショートカットを調べて直す。失敗はすべて無視する（起動を妨げない）。
#[cfg(windows)]
pub fn repair_pins() {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };

    let (Ok(exe), Some(appdata)) = (std::env::current_exe(), std::env::var_os("APPDATA")) else {
        return;
    };
    let Some(exe) = exe.to_str() else {
        return;
    };
    let pinned = std::path::PathBuf::from(appdata)
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned");

    let initialized =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if initialized.is_err() {
        return;
    }
    for dir in ["TaskBar", "StartMenu"] {
        let Ok(entries) = std::fs::read_dir(pinned.join(dir)) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                // COM オブジェクトは関数内で解放されるので、CoUninitialize より前に消える。
                let _ = unsafe { repair_shortcut(&path, exe) };
            }
        }
    }
    unsafe { CoUninitialize() };
}

/// 1 件を調べ、条件に合えばアイコンを exe 自身のものに差し替える。
#[cfg(windows)]
unsafe fn repair_shortcut(lnk: &std::path::Path, exe: &str) -> windows::core::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    };
    use windows::Win32::UI::Shell::{
        IShellLinkW, SHChangeNotify, ShellLink, SHCNE_UPDATEITEM, SHCNF_PATHW,
    };

    fn from_wide(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    let lnk: Vec<u16> = lnk.as_os_str().encode_wide().chain(Some(0)).collect();
    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
    let file: IPersistFile = link.cast()?;
    file.Load(PCWSTR(lnk.as_ptr()), STGM_READ)?;

    let mut target = [0u16; 1024];
    link.GetPath(&mut target, std::ptr::null_mut(), 0)?;
    if !is_same_exe(&from_wide(&target), exe) {
        return Ok(());
    }
    let mut icon = [0u16; 1024];
    let mut index = 0;
    link.GetIconLocation(&mut icon, &mut index)?;
    if !is_msi_product_icon(&from_wide(&icon)) {
        return Ok(());
    }

    let exe: Vec<u16> = exe.encode_utf16().chain(Some(0)).collect();
    link.SetIconLocation(PCWSTR(exe.as_ptr()), 0)?;
    file.Save(PCWSTR(lnk.as_ptr()), true)?;
    SHChangeNotify(
        SHCNE_UPDATEITEM,
        SHCNF_PATHW,
        Some(lnk.as_ptr().cast()),
        None,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUID: &str = "{1A2B3C4D-5E6F-7a8b-9c0d-1E2F3A4B5C6D}";

    #[test]
    fn detects_msi_product_icon() {
        assert!(is_msi_product_icon(&format!(
            r"C:\Windows\Installer\{GUID}\ProductIcon"
        )));
        assert!(is_msi_product_icon(&format!(
            r"%SystemRoot%\INSTALLER\{GUID}\producticon"
        )));
    }

    #[test]
    fn ignores_other_icon_locations() {
        for location in [
            String::new(),
            "ProductIcon".to_string(),
            r"C:\Program Files\shirube-filer\shirube-filer.exe".to_string(),
            format!(r"C:\Windows\Installer\{GUID}\OtherIcon"),
            format!(r"C:\Windows\Installer\{GUID}\ProductIcon.ico"),
            format!(r"C:\Windows\Installer\{GUID}\sub\ProductIcon"),
            format!(r"C:\Users\me\AppData\Roaming\Microsoft\Installer2\{GUID}\ProductIcon"),
            format!(r"C:\Apps\{GUID}\ProductIcon"),
            r"C:\Windows\Installer\ProductIcon".to_string(),
            r"C:\Windows\Installer\{not-a-guid}\ProductIcon".to_string(),
            r"C:\Windows\Installer\1A2B3C4D-5E6F-7a8b-9c0d-1E2F3A4B5C6D\ProductIcon".to_string(),
        ] {
            assert!(!is_msi_product_icon(&location), "{location}");
        }
    }

    #[test]
    fn compares_exe_paths() {
        let exe = r"C:\Program Files\shirube-filer\shirube-filer.exe";
        assert!(is_same_exe(exe, exe));
        assert!(is_same_exe(&exe.to_uppercase(), exe));
        assert!(is_same_exe(exe, &format!(r"\\?\{exe}")));
        assert!(!is_same_exe(r"C:\Program Files\other\other.exe", exe));
        assert!(!is_same_exe(r"C:\old\shirube-filer.exe", exe));
        assert!(!is_same_exe("", exe));
    }
}
