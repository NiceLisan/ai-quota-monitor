use crate::geometry::dpi_scale_px;
use crate::SurfaceConfig;
use quota_core::{format_countdown_compact, ProviderId, TaskbarLayout, TaskbarSummary};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

const AC_SRC_OVER: u8 = 0x00;
const AC_SRC_ALPHA: u8 = 0x01;

pub struct SurfaceRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
}

impl SurfaceRenderer {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory failed: {e}"))?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory failed: {e}"))?;
            Ok(Self {
                d2d_factory,
                dwrite_factory,
            })
        }
    }

    pub fn measure_taskbar_capsule(
        &self,
        summary: &TaskbarSummary,
        layout: TaskbarLayout,
        dpi: u32,
    ) -> (i32, i32) {
        let count = summary.items.len().max(2);
        match layout {
            TaskbarLayout::Compact2x2 => {
                let w = if count >= 3 { 142.0 } else { 132.0 };
                (dpi_scale_px(w, dpi), dpi_scale_px(38.0, dpi))
            }
            TaskbarLayout::SingleLine => {
                let w = 64.0 * count as f32 + 64.0;
                (
                    dpi_scale_px(w.clamp(160.0, 290.0), dpi),
                    dpi_scale_px(30.0, dpi),
                )
            }
            TaskbarLayout::Vertical => {
                let h = 19.0 * (count + 1) as f32 + 12.0;
                (dpi_scale_px(58.0, dpi), dpi_scale_px(h.max(54.0), dpi))
            }
        }
    }

    pub fn measure_floating_pill(&self, summary: &TaskbarSummary, dpi: u32) -> (i32, i32) {
        let count = summary.items.len().max(2);
        let w = 68.0 * count as f32 + 76.0;
        (
            dpi_scale_px(w.clamp(180.0, 320.0), dpi),
            dpi_scale_px(30.0, dpi),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_layered(
        &self,
        hwnd: HWND,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        dpi: u32,
        is_floating: bool,
        summary: &TaskbarSummary,
        cfg: &SurfaceConfig,
        now_utc: i64,
    ) -> Result<(), String> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        unsafe {
            let screen_dc = GetDC(HWND::default());
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(HWND::default(), screen_dc);
                return Err("CreateCompatibleDC failed".into());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(
                |e| {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(HWND::default(), screen_dc);
                    format!("CreateDIBSection failed: {e}")
                },
            )?;
            let old_obj = SelectObject(mem_dc, hbmp);

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                ..Default::default()
            };

            let rt: ID2D1DCRenderTarget = self
                .d2d_factory
                .CreateDCRenderTarget(&rt_props)
                .map_err(|e| format!("CreateDCRenderTarget failed: {e}"))?;

            let bind_rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            rt.BindDC(mem_dc, &bind_rect)
                .map_err(|e| format!("BindDC failed: {e}"))?;

            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let scale = (dpi.max(96) as f32) / 96.0;
            let dip_w = width as f32 / scale;
            let dip_h = height as f32 / scale;

            let _ = self.draw_surface(&rt, dip_w, dip_h, is_floating, summary, cfg, now_utc);
            let draw_res = rt.EndDraw(None, None);

            let dst_pt = POINT { x, y };
            let src_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: width,
                cy: height,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA,
            };
            let ulw_res = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&dst_pt),
                Some(&size),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

            SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(HWND::default(), screen_dc);

            if let Err(e) = draw_res {
                return Err(format!("EndDraw failed: {e}"));
            }
            if let Err(e) = ulw_res {
                return Err(format!("UpdateLayeredWindow failed: {e}"));
            }
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_surface(
        &self,
        rt: &ID2D1DCRenderTarget,
        dip_w: f32,
        dip_h: f32,
        is_floating: bool,
        summary: &TaskbarSummary,
        cfg: &SurfaceConfig,
        now_utc: i64,
    ) -> Result<(), windows::core::Error> {
        let (bg, border, text_primary, text_muted) = if cfg.dark_theme {
            (
                rgba(0x0F, 0x15, 0x23, if is_floating { 0.94 } else { 0.86 }),
                rgba(0x23, 0x2F, 0x4A, 0.95),
                rgba(0xEE, 0xF3, 0xFF, 1.0),
                rgba(0x96, 0xA5, 0xC4, 1.0),
            )
        } else {
            (
                rgba(0xF6, 0xF8, 0xFC, 0.95),
                rgba(0xD0, 0xD8, 0xE8, 0.95),
                rgba(0x16, 0x1E, 0x31, 1.0),
                rgba(0x52, 0x62, 0x7D, 1.0),
            )
        };

        let bg_brush = unsafe { rt.CreateSolidColorBrush(&bg, None)? };
        let border_brush = unsafe { rt.CreateSolidColorBrush(&border, None)? };
        let primary_brush = unsafe { rt.CreateSolidColorBrush(&text_primary, None)? };
        let muted_brush = unsafe { rt.CreateSolidColorBrush(&text_muted, None)? };

        let radius = if is_floating { dip_h * 0.5 } else { 8.0 };
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.75,
                top: 0.75,
                right: dip_w - 0.75,
                bottom: dip_h - 0.75,
            },
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            rt.FillRoundedRectangle(&rr, &bg_brush);
            rt.DrawRoundedRectangle(&rr, &border_brush, 1.0, None);
        }

        let countdown = summary
            .soonest_reset_at_utc
            .map(|ts| format_countdown_compact(ts.saturating_sub(now_utc)))
            .unwrap_or_else(|| "待激活".to_string());

        let layout = if is_floating {
            TaskbarLayout::SingleLine
        } else {
            cfg.taskbar_layout
        };

        match layout {
            TaskbarLayout::Compact2x2 => {
                let fmt = self.make_text_format(10.5, false)?;
                let fmt_bold = self.make_text_format(10.5, true)?;
                let col_w = (dip_w - 12.0) * 0.5;
                let row_h = (dip_h - 4.0) * 0.5;

                // Row 1: items[0], items[1]
                for (idx, item) in summary.items.iter().take(2).enumerate() {
                    let cx = 7.0 + col_w * idx as f32;
                    let cy = 2.0;
                    self.draw_item_cell(
                        rt,
                        cx,
                        cy,
                        col_w,
                        row_h,
                        item,
                        cfg,
                        &fmt,
                        &fmt_bold,
                        &primary_brush,
                    )?;
                }
                // Row 2 Left: item[2] (e.g. Cursor) if present
                if let Some(item) = summary.items.get(2) {
                    self.draw_item_cell(
                        rt,
                        7.0,
                        2.0 + row_h,
                        col_w,
                        row_h,
                        item,
                        cfg,
                        &fmt,
                        &fmt_bold,
                        &primary_brush,
                    )?;
                } else if summary.kill_switch_active {
                    draw_text(
                        rt,
                        "暂停",
                        7.0,
                        2.0 + row_h,
                        col_w,
                        row_h,
                        &fmt,
                        &muted_brush,
                    );
                }

                // Row 2 Right: soonest countdown
                let cd_text = format!("↻ {countdown}");
                draw_text(
                    rt,
                    &cd_text,
                    7.0 + col_w,
                    2.0 + row_h,
                    col_w - 2.0,
                    row_h,
                    &fmt,
                    &muted_brush,
                );
            }
            TaskbarLayout::SingleLine => {
                let fmt = self.make_text_format(11.0, false)?;
                let fmt_bold = self.make_text_format(11.0, true)?;
                let mut x = 10.0;
                let slot_w = 64.0;
                for item in &summary.items {
                    self.draw_item_cell(
                        rt,
                        x,
                        0.0,
                        slot_w,
                        dip_h,
                        item,
                        cfg,
                        &fmt,
                        &fmt_bold,
                        &primary_brush,
                    )?;
                    x += slot_w;
                }
                let cd_text = format!("↻ {countdown}");
                draw_text(
                    rt,
                    &cd_text,
                    x,
                    0.0,
                    (dip_w - x - 8.0).max(40.0),
                    dip_h,
                    &fmt,
                    &muted_brush,
                );
            }
            TaskbarLayout::Vertical => {
                let fmt = self.make_text_format(10.0, false)?;
                let fmt_bold = self.make_text_format(10.0, true)?;
                let mut y = 5.0;
                for item in &summary.items {
                    self.draw_item_cell(
                        rt,
                        5.0,
                        y,
                        dip_w - 10.0,
                        18.0,
                        item,
                        cfg,
                        &fmt,
                        &fmt_bold,
                        &primary_brush,
                    )?;
                    y += 19.0;
                }
                draw_text(
                    rt,
                    &countdown,
                    5.0,
                    y,
                    dip_w - 10.0,
                    18.0,
                    &fmt,
                    &muted_brush,
                );
            }
        }

        if summary.kill_switch_active {
            let warn = unsafe { rt.CreateSolidColorBrush(&rgba(0xF5, 0x9E, 0x0B, 1.0), None)? };
            unsafe {
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: dip_w - 6.0,
                            y: 6.0,
                        },
                        radiusX: 2.5,
                        radiusY: 2.5,
                    },
                    &warn,
                );
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_item_cell(
        &self,
        rt: &ID2D1DCRenderTarget,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        item: &quota_core::TaskbarProviderItem,
        cfg: &SurfaceConfig,
        fmt: &IDWriteTextFormat,
        fmt_bold: &IDWriteTextFormat,
        text_brush: &ID2D1SolidColorBrush,
    ) -> Result<(), windows::core::Error> {
        let dot_color = dot_color_for(item, cfg);
        let dot_brush = unsafe { rt.CreateSolidColorBrush(&dot_color, None)? };
        unsafe {
            rt.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: x + 3.5,
                        y: y + h * 0.5,
                    },
                    radiusX: 2.8,
                    radiusY: 2.8,
                },
                &dot_brush,
            );
        }
        let pct = match item.remaining_percent {
            Some(v) => format!("{} {}%", item.short_label, v.round() as i32),
            None => format!("{} --", item.short_label),
        };
        let active_fmt = if item.is_focused && cfg.focus_aware_priority {
            fmt_bold
        } else {
            fmt
        };
        draw_text(rt, &pct, x + 9.0, y, w - 9.0, h, active_fmt, text_brush);
        Ok(())
    }

    fn make_text_format(
        &self,
        size: f32,
        bold: bool,
    ) -> Result<IDWriteTextFormat, windows::core::Error> {
        let weight = if bold {
            DWRITE_FONT_WEIGHT_BOLD
        } else {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        };
        unsafe {
            let fmt = self.dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(fmt)
        }
    }
}

fn dot_color_for(item: &quota_core::TaskbarProviderItem, cfg: &SurfaceConfig) -> D2D1_COLOR_F {
    if item.auth_expired {
        return rgba(0xF0, 0x6A, 0x78, 1.0);
    }
    if let Some(pct) = item.remaining_percent {
        if pct <= cfg.danger_remaining_percent {
            return rgba(0xF0, 0x6A, 0x78, 1.0);
        }
        if pct <= cfg.warn_remaining_percent {
            return rgba(0xF5, 0x9E, 0x0B, 1.0);
        }
    }
    if item.degraded {
        return rgba(0xF5, 0x9E, 0x0B, 0.85);
    }
    match item.provider_id {
        ProviderId::Antigravity => rgba(0x4E, 0x98, 0xFF, 1.0),
        ProviderId::Codex => rgba(0x2E, 0xCC, 0x8F, 1.0),
        ProviderId::Cursor => rgba(0x9B, 0x7B, 0xFF, 1.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    rt: &ID2D1DCRenderTarget,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fmt: &IDWriteTextFormat,
    brush: &ID2D1SolidColorBrush,
) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let rect = D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    unsafe {
        rt.DrawText(
            &utf16,
            fmt,
            &rect,
            brush,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Non-intrusive startup/CI smoke check verifying Direct2D + DirectWrite factories initialize.
pub fn self_check_direct2d() -> Result<String, String> {
    let renderer = SurfaceRenderer::new()?;
    let (w, h) = renderer.measure_taskbar_capsule(
        &TaskbarSummary {
            items: vec![],
            soonest_reset_at_utc: None,
            soonest_reset_pool_label: None,
            kill_switch_active: false,
            focused_provider: None,
            generated_at_utc: 0,
        },
        TaskbarLayout::Compact2x2,
        96,
    );
    Ok(format!("direct2d-ok({w}x{h})"))
}
