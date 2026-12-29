use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APP_ID: &str = "com.funcc.ai-quota-monitor";

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn escape_ps_single_quoted(input: &str) -> String {
    input.replace('\'', "''")
}

/// Best-effort non-blocking native Windows Toast notification without legacy WinRT crate deps.
pub fn show_toast(title: &str, body: &str) {
    let title_xml = escape_ps_single_quoted(&escape_xml(title));
    let body_xml = escape_ps_single_quoted(&escape_xml(body));
    let script = format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{title_xml}</text><text id=\"2\">{body_xml}</text></binding></visual></toast>'); \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{APP_ID}').Show($toast)"
    );

    let res = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    if let Err(err) = res {
        tracing::debug!(error = %err, "failed to dispatch Windows toast notification");
    }
}
