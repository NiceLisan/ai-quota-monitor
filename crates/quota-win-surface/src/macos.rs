use std::path::Path;

pub const LAUNCH_AGENT_LABEL: &str = "com.funcc.ai-quota-monitor";

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn escape_applescript(input: &str) -> String {
    input.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Returns `true` when running directly from a mounted macOS DMG (`/Volumes/...`),
/// so LaunchAgent registration never writes an ephemeral path.
pub fn is_ephemeral_dmg_mount_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("/Volumes/")
}

/// Generates a user-level macOS LaunchAgent property list (`.plist`) XML document.
pub fn build_launch_agent_plist(label: &str, exe_path: &str) -> String {
    let label_xml = escape_xml(label);
    let exe_xml = escape_xml(exe_path);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label_xml}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_xml}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg(target_os = "macos")]
fn launch_agent_plist_path() -> Result<std::path::PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "无法解析用户主目录".to_string())?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist")))
}

#[cfg(target_os = "macos")]
pub fn is_autostart_enabled() -> bool {
    launch_agent_plist_path().is_ok_and(|p| p.exists())
}

#[cfg(target_os = "macos")]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let plist_path = launch_agent_plist_path()?;
    if !enabled {
        if plist_path.exists() {
            std::fs::remove_file(&plist_path).map_err(|e| format!("移除 LaunchAgent 失败: {e}"))?;
        }
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if is_ephemeral_dmg_mount_path(&exe) {
        return Ok(());
    }
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
    }
    let plist = build_launch_agent_plist(LAUNCH_AGENT_LABEL, &exe.to_string_lossy());
    let tmp_path = plist_path.with_extension("plist.tmp");
    std::fs::write(&tmp_path, plist).map_err(|e| format!("写入 LaunchAgent 临时文件失败: {e}"))?;
    std::fs::rename(&tmp_path, &plist_path).map_err(|e| format!("更新 LaunchAgent 失败: {e}"))?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn show_toast(title: &str, body: &str) {
    use std::process::{Command, Stdio};
    let script = format!(
        "display notification \"{}\" with title \"{}\"",
        escape_applescript(body),
        escape_applescript(title)
    );
    let res = Command::new("osascript")
        .args(["-e", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(err) = res {
        tracing::debug!(error = %err, "failed to dispatch macOS notification");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_xml_special_characters() {
        let plist = build_launch_agent_plist(
            LAUNCH_AGENT_LABEL,
            "/Applications/AI & Quota <Monitor>.app/Contents/MacOS/ai-quota-monitor",
        );
        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains("<string>com.funcc.ai-quota-monitor</string>"));
        assert!(plist.contains(
            "<string>/Applications/AI &amp; Quota &lt;Monitor&gt;.app/Contents/MacOS/ai-quota-monitor</string>"
        ));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<false/>"));
    }

    #[test]
    fn detects_ephemeral_dmg_mount_paths() {
        assert!(is_ephemeral_dmg_mount_path(Path::new(
            "/Volumes/AI Quota Monitor/AI Quota Monitor.app/Contents/MacOS/ai-quota-monitor"
        )));
        assert!(!is_ephemeral_dmg_mount_path(Path::new(
            "/Applications/AI Quota Monitor.app/Contents/MacOS/ai-quota-monitor"
        )));
    }
}
