//! Files from a server or web page: what they do when opened, and where they came from.
use std::path::Path;

/// Line breaks and invisible or direction-changing characters could make a name or
/// command read differently from what it is.
pub fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// Types whose usual default application runs the file or something it names.
pub fn runs_when_opened(path: &str) -> bool {
    const TYPES: &[&str] = &[
        "app", "appimage", "application", "appref-ms", "bat", "chm", "cmd", "com", "command", "cpl",
        "deb", "desktop", "dmg", "exe", "gadget", "hta", "img", "inf", "ins", "iso", "jar", "jnlp",
        "js", "jse", "library-ms", "lnk", "mpkg", "msc", "msi", "msix", "msixbundle", "msp", "mst",
        "pif", "pkg", "ps1", "psc1", "py", "pyc", "pyw", "pyz", "rdp", "reg", "rpm", "run", "scf",
        "scr", "sct", "search-ms", "settingcontent-ms", "sh", "terminal", "tool", "url", "vb", "vbe",
        "vbs", "vhd", "vhdx", "workflow", "ws", "wsc", "wsf", "wsh", "xll",
    ];
    // Windows ignores dots and spaces at the end of a name.
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default().trim_end_matches(['.', ' ']);
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| TYPES.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Names Windows would send to a device, another drive or a hidden stream of a file,
/// or would silently change.
pub fn is_plain_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = |prefix| {
        stem.strip_prefix(prefix).is_some_and(|n: &str| {
            matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
    };
    !name.is_empty()
        && !name.ends_with([' ', '.'])
        && !name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !numbered("COM")
        && !numbered("LPT")
}

/// Give a file the Windows "from the internet" mark, so SmartScreen and Office still
/// warn when it is opened. `source` is a file whose own mark is kept if it has one.
/// Volumes without alternate streams cannot hold a mark; the file itself is unaffected.
pub fn mark_from_internet(file: &Path, source: Option<&Path>) {
    if !cfg!(windows) {
        return;
    }
    let stream = |path: &Path| {
        let mut name = path.as_os_str().to_owned();
        name.push(":Zone.Identifier");
        name
    };
    let mark = match source {
        Some(source) => match std::fs::read(stream(source)) {
            Ok(mark) if mark.len() <= 64 * 1024 => mark,
            _ => return,
        },
        None => b"[ZoneTransfer]\r\nZoneId=3\r\n".to_vec(),
    };
    let _ = std::fs::write(stream(file), mark);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_recognized_behind_misleading_names() {
        for name in ["/srv/invoice.pdf.exe", "a.LNK", "x.js", "run.exe. .", r"dir\setup.Msi", "/x/y.sh"] {
            assert!(runs_when_opened(name), "{name}");
        }
        for name in ["/srv/invoice.pdf", "exe", "/a.exe/readme", "notes.txt", "photo.png", "page.html", ""] {
            assert!(!runs_when_opened(name), "{name}");
        }
    }

    #[test]
    fn windows_devices_and_streams_are_not_file_names() {
        for name in ["NUL", "con.txt", "com1", "LPT9.log", "a.txt:b", "C:x", r"a\b", "a. ", "a.", "", "a\tb"] {
            assert!(!is_plain_windows_name(name), "{name}");
        }
        for name in ["notes.txt", "console", "com10", "报告.pdf", ".bashrc", "a b"] {
            assert!(is_plain_windows_name(name), "{name}");
        }
    }
}
