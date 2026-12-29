use winrt_notification::{Duration, Toast};

const APP_ID: &str = "com.funcc.ai-quota-monitor";

/// Best-effort native Windows Toast notification. Never panics if notifications are muted.
pub fn show_toast(title: &str, body: &str) {
    let res = Toast::new(APP_ID)
        .title(title)
        .text1(body)
        .duration(Duration::Short)
        .show();
    if let Err(err) = res {
        // Fallback to PowerShell AUMID when running portable without Start Menu shortcut registration.
        tracing::debug!(error = %err, "winrt toast failed; falling back to default AUMID");
        let _ = Toast::new(Toast::POWERSHELL_APP_ID)
            .title(title)
            .text1(body)
            .duration(Duration::Short)
            .show();
    }
}
