use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x + w.max(0),
            bottom: y + h.max(0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarOrientation {
    Bottom,
    Top,
    Left,
    Right,
}

/// Scales logical pixels (at 96 DPI) to physical pixels.
pub fn dpi_scale_px(logical_px: f32, dpi: u32) -> i32 {
    let scale = (dpi.max(96) as f32) / 96.0;
    (logical_px * scale).round() as i32
}

pub fn detect_taskbar_orientation(taskbar: Rect, monitor: Rect) -> TaskbarOrientation {
    if taskbar.height() > taskbar.width() {
        let mid_x = (taskbar.left + taskbar.right) / 2;
        let mon_mid_x = (monitor.left + monitor.right) / 2;
        if mid_x < mon_mid_x {
            TaskbarOrientation::Left
        } else {
            TaskbarOrientation::Right
        }
    } else {
        let mid_y = (taskbar.top + taskbar.bottom) / 2;
        let mon_mid_y = (monitor.top + monitor.bottom) / 2;
        if mid_y < mon_mid_y {
            TaskbarOrientation::Top
        } else {
            TaskbarOrientation::Bottom
        }
    }
}

/// Computes DPI-aware placement anchored adjacent to `TrayNotifyWnd` on horizontal taskbars
/// or centered cleanly above the tray area on vertical taskbars.
pub fn compute_taskbar_capsule_rect(
    taskbar: Rect,
    tray_notify: Option<Rect>,
    orientation: TaskbarOrientation,
    capsule_w: i32,
    capsule_h: i32,
    offset_x_px: i32,
    gap_px: i32,
) -> Rect {
    match orientation {
        TaskbarOrientation::Bottom | TaskbarOrientation::Top => {
            let right_anchor = tray_notify
                .map(|t| t.left)
                .unwrap_or(taskbar.right)
                .saturating_sub(gap_px)
                .saturating_add(offset_x_px);
            let max_left = (taskbar.right - capsule_w - 2).max(taskbar.left + 2);
            let left = (right_anchor - capsule_w).clamp(taskbar.left + 2, max_left);
            let top = taskbar.top + (taskbar.height() - capsule_h) / 2;
            Rect::from_xywh(left, top, capsule_w, capsule_h)
        }
        TaskbarOrientation::Left | TaskbarOrientation::Right => {
            let bottom_anchor = tray_notify
                .map(|t| t.top)
                .unwrap_or(taskbar.bottom)
                .saturating_sub(gap_px);
            let left = taskbar.left + (taskbar.width() - capsule_w) / 2;
            let max_top = (taskbar.bottom - capsule_h - 2).max(taskbar.top + 2);
            let top = (bottom_anchor - capsule_h).clamp(taskbar.top + 2, max_top);
            Rect::from_xywh(left, top, capsule_w, capsule_h)
        }
    }
}

pub fn compute_floating_rect_from_norm(
    work_area: Rect,
    norm_x: f32,
    norm_y: f32,
    w: i32,
    h: i32,
) -> Rect {
    let avail_w = (work_area.width() - w).max(0);
    let avail_h = (work_area.height() - h).max(0);
    let x = work_area.left + (avail_w as f32 * norm_x.clamp(0.0, 1.0)).round() as i32;
    let y = work_area.top + (avail_h as f32 * norm_y.clamp(0.0, 1.0)).round() as i32;
    Rect::from_xywh(x, y, w, h)
}

pub fn normalize_floating_pos(rect: Rect, work_area: Rect) -> (f32, f32) {
    let avail_w = (work_area.width() - rect.width()).max(1);
    let avail_h = (work_area.height() - rect.height()).max(1);
    let nx = ((rect.left - work_area.left) as f32 / avail_w as f32).clamp(0.0, 1.0);
    let ny = ((rect.top - work_area.top) as f32 / avail_h as f32).clamp(0.0, 1.0);
    (nx, ny)
}

/// Magnetic edge snapping within `threshold_px` against monitor work area edges.
pub fn snap_to_edges(rect: Rect, work_area: Rect, threshold_px: i32, margin_px: i32) -> Rect {
    let w = rect.width();
    let h = rect.height();
    let mut x = rect.left;
    let mut y = rect.top;

    if (x - work_area.left).abs() <= threshold_px {
        x = work_area.left + margin_px;
    } else if (work_area.right - rect.right).abs() <= threshold_px {
        x = work_area.right - w - margin_px;
    }

    if (y - work_area.top).abs() <= threshold_px {
        y = work_area.top + margin_px;
    } else if (work_area.bottom - rect.bottom).abs() <= threshold_px {
        y = work_area.bottom - h - margin_px;
    }

    let max_x = (work_area.right - w).max(work_area.left);
    let max_y = (work_area.bottom - h).max(work_area.top);
    Rect::from_xywh(
        x.clamp(work_area.left, max_x),
        y.clamp(work_area.top, max_y),
        w,
        h,
    )
}

/// Checks whether a foreground window fully covers a monitor rectangle (fullscreen game/video).
pub fn is_rect_covering_monitor(foreground: Rect, monitor: Rect) -> bool {
    foreground.left <= monitor.left + 1
        && foreground.top <= monitor.top + 1
        && foreground.right >= monitor.right - 1
        && foreground.bottom >= monitor.bottom - 1
}

/// Anchors the Tauri popup neatly above/below the clicked taskbar capsule inside monitor work area.
pub fn compute_popup_position(
    anchor: Rect,
    work_area: Rect,
    popup_w: i32,
    popup_h: i32,
    gap_px: i32,
) -> (i32, i32) {
    let anchor_cx = anchor.left + anchor.width() / 2;
    let ideal_x = anchor_cx - popup_w / 2;
    let max_x = (work_area.right - popup_w - gap_px).max(work_area.left + gap_px);
    let x = ideal_x.clamp(work_area.left + gap_px, max_x);

    let above_y = anchor.top - popup_h - gap_px;
    let y = if above_y >= work_area.top + gap_px {
        above_y
    } else {
        let below_y = anchor.bottom + gap_px;
        let max_y = (work_area.bottom - popup_h - gap_px).max(work_area.top + gap_px);
        below_y.clamp(work_area.top + gap_px, max_y)
    };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_taskbar_capsule_anchors_left_of_tray_notify() {
        let taskbar = Rect::from_xywh(0, 1032, 1920, 48);
        let tray = Rect::from_xywh(1650, 1032, 270, 48);
        let r = compute_taskbar_capsule_rect(
            taskbar,
            Some(tray),
            TaskbarOrientation::Bottom,
            140,
            40,
            0,
            8,
        );
        assert_eq!(r.right, 1642);
        assert_eq!(r.left, 1502);
        assert_eq!(r.top, 1036);
        assert_eq!(r.height(), 40);
    }

    #[test]
    fn vertical_taskbar_capsule_stacks_above_tray() {
        let taskbar = Rect::from_xywh(0, 0, 64, 1080);
        let monitor = Rect::from_xywh(0, 0, 1920, 1080);
        let tray = Rect::from_xywh(0, 920, 64, 160);
        assert_eq!(
            detect_taskbar_orientation(taskbar, monitor),
            TaskbarOrientation::Left
        );
        let r = compute_taskbar_capsule_rect(
            taskbar,
            Some(tray),
            TaskbarOrientation::Left,
            56,
            96,
            0,
            6,
        );
        assert_eq!(r.bottom, 914);
        assert_eq!(r.left, 4);
    }

    #[test]
    fn magnetic_snap_clamps_and_snaps_within_threshold() {
        let wa = Rect::from_xywh(0, 0, 1920, 1032);
        let near_right_bottom = Rect::from_xywh(1712, 994, 200, 32);
        let snapped = snap_to_edges(near_right_bottom, wa, 12, 8);
        assert_eq!(snapped.right, 1912);
        assert_eq!(snapped.bottom, 1024);
    }

    #[test]
    fn dpi_scaling_and_fullscreen_detection() {
        assert_eq!(dpi_scale_px(100.0, 96), 100);
        assert_eq!(dpi_scale_px(100.0, 144), 150);
        assert_eq!(dpi_scale_px(100.0, 192), 200);
        let mon = Rect::from_xywh(0, 0, 2560, 1440);
        assert!(is_rect_covering_monitor(
            Rect::from_xywh(0, 0, 2560, 1440),
            mon
        ));
        assert!(!is_rect_covering_monitor(
            Rect::from_xywh(0, 0, 2560, 1392),
            mon
        ));
    }

    #[test]
    fn popup_stays_inside_work_area_above_bottom_taskbar() {
        let wa = Rect::from_xywh(0, 0, 1920, 1032);
        let anchor = Rect::from_xywh(1600, 1036, 140, 40);
        let (x, y) = compute_popup_position(anchor, wa, 348, 560, 8);
        assert_eq!(x, 1496);
        assert_eq!(y, 468);
    }
}
