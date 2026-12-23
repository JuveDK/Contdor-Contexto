//! Renderizador Direct2D + DirectWrite de alta nitidez (Per-Monitor DPI Aware).

use crate::config::AutoFollowMode;
use crate::model::{compact_k, format_thousands, ChatMetrics, CompactPhase, PressureLevel};
use windows::core::Interface;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// Factor de escala visual global del tablero HUD (0.625 = +25% sobre 0.5, equivalente a 62.5% del tamaño base).
pub const HUD_SCALE: f32 = 0.625;
const HUD_BASE_WIDTH_DIP: f32 = 496.0;
const HUD_BASE_COLLAPSED_HEIGHT_DIP: f32 = 54.0;
const HUD_BASE_EXPANDED_HEIGHT_DIP: f32 = 356.0;

/// Dimensiones lógicas en DIPs de la barra flotante (escaladas por `HUD_SCALE`).
pub const HUD_WIDTH_DIP: f32 = HUD_BASE_WIDTH_DIP * HUD_SCALE;
pub const HUD_COLLAPSED_HEIGHT_DIP: f32 = HUD_BASE_COLLAPSED_HEIGHT_DIP * HUD_SCALE;
pub const HUD_EXPANDED_HEIGHT_DIP: f32 = HUD_BASE_EXPANDED_HEIGHT_DIP * HUD_SCALE;
/// Umbral horizontal (DIPs) que separa título y conteo numérico en el encabezado.
pub const HUD_HEADER_NUMS_X_DIP: f32 = 212.0 * HUD_SCALE;
const TOOLTIP_MAX_TEXT_WIDTH_DIP: f32 = 296.0;
const TOOLTIP_PAD_X_DIP: f32 = 11.0;
const TOOLTIP_PAD_Y_DIP: f32 = 9.0;
const TOOLTIP_GAP_DIP: f32 = 5.0;

#[inline]
const fn sc(v: f32) -> f32 {
    v * HUD_SCALE
}

#[inline]
fn rect_s(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    rect_f(sc(left), sc(top), sc(right), sc(bottom))
}

/// Snapshot inmutable pasado al renderizador en cada frame.
pub struct RenderSnapshot<'a> {
    pub active: Option<&'a ChatMetrics>,
    pub recent: &'a [&'a ChatMetrics],
    pub auto_follow: bool,
    pub auto_mode: AutoFollowMode,
    pub auto_compact_180k: bool,
    pub compact_phase: CompactPhase,
    pub always_on_top: bool,
    pub expanded: bool,
    pub hover_expand: bool,
    pub hover_pin: bool,
    pub hover_compact_now: bool,
    pub hover_auto_compact: bool,
    pub hover_topmost: bool,
    pub hover_row: Option<usize>,
    pub pulse_on: bool,
    pub fg_paused: bool,
}

/// Recursos Direct2D / DirectWrite asociados al HUD y a su globo de información flotante.
pub struct D2dRenderer {
    d2d_factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: Option<ID2D1HwndRenderTarget>,
    tooltip_target: Option<ID2D1HwndRenderTarget>,
    fmt_title: IDWriteTextFormat,
    fmt_sub: IDWriteTextFormat,
    fmt_num: IDWriteTextFormat,
    fmt_num_small: IDWriteTextFormat,
    fmt_btn: IDWriteTextFormat,
    fmt_row_num: IDWriteTextFormat,
    fmt_tip_title: IDWriteTextFormat,
    fmt_tip_body: IDWriteTextFormat,
}

impl D2dRenderer {
    /// Inicializa las fábricas Direct2D y DirectWrite y las fuentes tipográficas.
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: Creación estándar de fábricas COM Direct2D/DirectWrite de uso en hilo UI.
        unsafe {
            let d2d_factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let fmt_title = make_format(
                &dwrite,
                "Segoe UI",
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                sc(12.0),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_sub = make_format(
                &dwrite,
                "Segoe UI",
                DWRITE_FONT_WEIGHT_NORMAL,
                sc(10.5),
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_num = make_format(
                &dwrite,
                "Cascadia Mono",
                DWRITE_FONT_WEIGHT_BOLD,
                sc(14.5),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_num_small = make_format(
                &dwrite,
                "Cascadia Mono",
                DWRITE_FONT_WEIGHT_NORMAL,
                sc(10.5),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_btn = make_format(
                &dwrite,
                "Segoe UI",
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                sc(10.0),
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_row_num = make_format(
                &dwrite,
                "Cascadia Mono",
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                sc(11.5),
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_tip_title = make_format(
                &dwrite,
                "Segoe UI",
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                11.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;
            let fmt_tip_body = make_format(
                &dwrite,
                "Segoe UI",
                DWRITE_FONT_WEIGHT_NORMAL,
                10.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;

            Ok(Self {
                d2d_factory,
                dwrite,
                target: None,
                tooltip_target: None,
                fmt_title,
                fmt_sub,
                fmt_num,
                fmt_num_small,
                fmt_btn,
                fmt_row_num,
                fmt_tip_title,
                fmt_tip_body,
            })
        }
    }

    /// Ajusta el tamaño del render target tras redimensionar la ventana.
    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        resize_hwnd_target(&mut self.target, width_px, height_px);
    }

    /// Ajusta el tamaño del render target del globo tooltip tras redimensionar.
    pub fn resize_tooltip(&mut self, width_px: u32, height_px: u32) {
        resize_hwnd_target(&mut self.tooltip_target, width_px, height_px);
    }

    /// Mide en DIPs el tamaño óptimo `(ancho, alto)` del globo para título y cuerpo con ajuste automático.
    pub fn measure_tooltip_dip(&self, title: &str, body: &str) -> (f32, f32) {
        let Ok((t_layout, t_m)) = create_measured_layout(
            &self.dwrite,
            &self.fmt_tip_title,
            title,
            TOOLTIP_MAX_TEXT_WIDTH_DIP,
        ) else {
            return (260.0, 74.0);
        };
        let Ok((b_layout, b_m)) = create_measured_layout(
            &self.dwrite,
            &self.fmt_tip_body,
            body,
            TOOLTIP_MAX_TEXT_WIDTH_DIP,
        ) else {
            return (260.0, 74.0);
        };
        let _ = (t_layout, b_layout);
        let text_w = t_m
            .width
            .max(b_m.width)
            .clamp(160.0, TOOLTIP_MAX_TEXT_WIDTH_DIP);
        let w = (text_w + TOOLTIP_PAD_X_DIP * 2.0).ceil();
        let h = (TOOLTIP_PAD_Y_DIP * 2.0 + t_m.height + TOOLTIP_GAP_DIP + b_m.height).ceil();
        (w, h)
    }

    /// Renderiza el globo de información oscuro con borde acentuado.
    pub fn render_tooltip(
        &mut self,
        tt_hwnd: HWND,
        title: &str,
        body: &str,
        accent: D2D1_COLOR_F,
    ) {
        let Ok(hwnd_rt) = ensure_hwnd_target(&self.d2d_factory, &mut self.tooltip_target, tt_hwnd)
        else {
            return;
        };
        let Ok(rt) = hwnd_rt.cast::<ID2D1RenderTarget>() else {
            return;
        };
        let Ok((t_layout, t_m)) = create_measured_layout(
            &self.dwrite,
            &self.fmt_tip_title,
            title,
            TOOLTIP_MAX_TEXT_WIDTH_DIP,
        ) else {
            return;
        };
        let Ok((b_layout, _)) = create_measured_layout(
            &self.dwrite,
            &self.fmt_tip_body,
            body,
            TOOLTIP_MAX_TEXT_WIDTH_DIP,
        ) else {
            return;
        };

        // SAFETY: Secuencia estándar BeginDraw/EndDraw en Direct2D sobre `tt_hwnd`.
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&color_rgba(0x0F, 0x17, 0x2A, 1.0)));

            let dpi_size = rt.GetSize();
            if let Ok(br_title) = rt.CreateSolidColorBrush(&color_rgba(0xF8, 0xFA, 0xFC, 1.0), None)
                && let Ok(br_body) =
                    rt.CreateSolidColorBrush(&color_rgba(0xCB, 0xD5, 0xE1, 1.0), None)
            {
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: TOOLTIP_PAD_X_DIP,
                        y: TOOLTIP_PAD_Y_DIP,
                    },
                    &t_layout,
                    &br_title,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: TOOLTIP_PAD_X_DIP,
                        y: TOOLTIP_PAD_Y_DIP + t_m.height + TOOLTIP_GAP_DIP,
                    },
                    &b_layout,
                    &br_body,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            if let Ok(br_border) = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    a: 0.65,
                    ..accent
                },
                None,
            ) {
                let border_rr = D2D1_ROUNDED_RECT {
                    rect: rect_f(
                        0.75,
                        0.75,
                        (dpi_size.width - 0.75).max(1.0),
                        (dpi_size.height - 0.75).max(1.0),
                    ),
                    radiusX: 7.0,
                    radiusY: 7.0,
                };
                rt.DrawRoundedRectangle(&border_rr, &br_border, 1.25, None);
            }

            if rt.EndDraw(None, None).is_err() {
                self.tooltip_target = None;
            }
        }
    }

    fn ensure_target(&mut self, hwnd: HWND) -> windows::core::Result<ID2D1HwndRenderTarget> {
        ensure_hwnd_target(&self.d2d_factory, &mut self.target, hwnd)
    }

    /// Renderiza el HUD completo (barra compacta + drawer opcional).
    pub fn render(&mut self, hwnd: HWND, snap: &RenderSnapshot<'_>) {
        let Ok(hwnd_rt) = self.ensure_target(hwnd) else {
            return;
        };
        let Ok(rt) = hwnd_rt.cast::<ID2D1RenderTarget>() else {
            return;
        };

        // SAFETY: Secuencia estándar BeginDraw/EndDraw en Direct2D sobre `hwnd`.
        unsafe {
            rt.BeginDraw();
            let bg = color_rgba(0x0D, 0x11, 0x17, 1.0);
            rt.Clear(Some(&bg));

            let accent = snap
                .active
                .map(|m| pressure_color(m.pressure()))
                .unwrap_or_else(|| color_rgba(0x64, 0x74, 0x8B, 1.0));

            let dpi_size = rt.GetSize();

            if let Ok(br_fg) = rt.CreateSolidColorBrush(&color_rgba(0xF1, 0xF5, 0xF9, 1.0), None)
                && let Ok(br_muted) =
                    rt.CreateSolidColorBrush(&color_rgba(0x94, 0xA3, 0xB8, 1.0), None)
                && let Ok(br_accent) = rt.CreateSolidColorBrush(&accent, None)
                && let Ok(br_track) =
                    rt.CreateSolidColorBrush(&color_rgba(0x1E, 0x29, 0x3B, 1.0), None)
                && let Ok(br_card) =
                    rt.CreateSolidColorBrush(&color_rgba(0x16, 0x1D, 0x29, 1.0), None)
                && let Ok(br_hover) =
                    rt.CreateSolidColorBrush(&color_rgba(0x23, 0x2D, 0x3F, 1.0), None)
            {
                self.draw_header(
                    &rt, snap, &br_fg, &br_muted, &br_accent, &br_track, &br_card, &br_hover,
                );
                if snap.expanded {
                    self.draw_drawer(
                        &rt, snap, &br_fg, &br_muted, &br_accent, &br_track, &br_card, &br_hover,
                    );
                }
                let border_rr = D2D1_ROUNDED_RECT {
                    rect: rect_f(
                        0.5,
                        0.5,
                        (dpi_size.width - 0.5).max(1.0),
                        (dpi_size.height - 0.5).max(1.0),
                    ),
                    radiusX: sc(7.0),
                    radiusY: sc(7.0),
                };
                if let Ok(br_border) = rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        a: 0.45,
                        ..accent
                    },
                    None,
                ) {
                    rt.DrawRoundedRectangle(&border_rr, &br_border, sc(1.25).max(0.85), None);
                }
            }

            if rt.EndDraw(None, None).is_err() {
                // D2DERR_RECREATE_TARGET u otro fallo de dispositivo: recrear en el siguiente frame.
                self.target = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_header(
        &self,
        rt: &ID2D1RenderTarget,
        snap: &RenderSnapshot<'_>,
        br_fg: &ID2D1SolidColorBrush,
        br_muted: &ID2D1SolidColorBrush,
        br_accent: &ID2D1SolidColorBrush,
        br_track: &ID2D1SolidColorBrush,
        br_card: &ID2D1SolidColorBrush,
        br_hover: &ID2D1SolidColorBrush,
    ) {
        unsafe {
            // Punto de estado vivo (latido cuando está generando o ejecutando herramientas)
            let is_running = snap.active.map(|m| m.is_running).unwrap_or(false);
            let dot_color = if is_running && snap.pulse_on {
                color_rgba(0x38, 0xBD, 0xF8, 1.0)
            } else {
                snap.active
                    .map(|m| pressure_color(m.pressure()))
                    .unwrap_or_else(|| color_rgba(0x64, 0x74, 0x8B, 1.0))
            };
            if let Ok(br_dot) = rt.CreateSolidColorBrush(&dot_color, None) {
                let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: sc(17.0),
                        y: sc(16.0),
                    },
                    radiusX: sc(4.5),
                    radiusY: sc(4.5),
                };
                rt.FillEllipse(&ellipse, &br_dot);
            }

            let (title_text, sub_text, num_text, pct_text, total_tokens) = match snap.active {
                Some(m) => {
                    let label = if !m.workspace.is_empty() {
                        format!("{} · {}", m.workspace, m.short_id())
                    } else if !m.title.is_empty() {
                        format!("{} · {}", m.title, m.short_id())
                    } else {
                        format!("Chat {}", m.short_id())
                    };
                    let mode_tag = if snap.auto_follow {
                        snap.auto_mode.sub_label()
                    } else {
                        "FIJO"
                    };
                    let state_str = if let Some(phase_lbl) = snap.compact_phase.status_label() {
                        phase_lbl.to_string()
                    } else if snap.fg_paused {
                        "En pausa (enfoca Antigravity)".to_string()
                    } else if let Some(tool) = &m.active_tool {
                        format!("⚡ {tool}")
                    } else if m.is_running {
                        "⚡ Procesando".to_string()
                    } else {
                        "En espera".to_string()
                    };
                    let real_limit = m.real_limit_tokens();
                    let sub = format!("{mode_tag} · {state_str} · {}", m.display_model_name());
                    let exact = m.exact_context_tokens();
                    let prefix = if m.post_compact_estimated { "~" } else { "" };
                    let num = format!("{prefix}{} / {}", format_thousands(exact), compact_k(real_limit));
                    let pct = if m.pending_tokens_est > 0 {
                        format!(
                            "{:.1}% (+~{})",
                            m.retention_percent(),
                            format_thousands(m.pending_tokens_est)
                        )
                    } else if exact >= real_limit {
                        format!(
                            "{:.1}% (+{})",
                            m.retention_percent(),
                            format_thousands(exact - real_limit)
                        )
                    } else {
                        format!(
                            "{:.1}% (-{})",
                            m.retention_percent(),
                            format_thousands(m.remaining_before_limit())
                        )
                    };
                    (label, sub, num, pct, exact)
                }
                None => (
                    "Sin chat activo".to_string(),
                    "Esperando actividad de Antigravity…".to_string(),
                    format!("0 / {}", compact_k(crate::model::RETENTION_LIMIT_TOKENS)),
                    "0.0%".to_string(),
                    0,
                ),
            };

            draw_str(
                rt,
                &self.fmt_title,
                &title_text,
                rect_s(28.0, 5.0, 214.0, 24.0),
                br_fg,
            );
            draw_str(
                rt,
                &self.fmt_sub,
                &sub_text,
                rect_s(28.0, 25.0, 214.0, 41.0),
                br_muted,
            );

            draw_str(
                rt,
                &self.fmt_num,
                &num_text,
                rect_s(214.0, 4.0, 372.0, 25.0),
                br_accent,
            );
            draw_str(
                rt,
                &self.fmt_num_small,
                &pct_text,
                rect_s(214.0, 25.0, 372.0, 41.0),
                br_muted,
            );

            // Botón superior derecho (col. 1): expandir/colapsar lista de chats
            let btn_exp = D2D1_ROUNDED_RECT {
                rect: rect_s(378.0, 6.0, 404.0, 23.0),
                radiusX: sc(4.0),
                radiusY: sc(4.0),
            };
            rt.FillRoundedRectangle(&btn_exp, if snap.hover_expand { br_hover } else { br_card });
            draw_str(
                rt,
                &self.fmt_btn,
                if snap.expanded { "▲" } else { "▼" },
                btn_exp.rect,
                br_fg,
            );

            // Botón inferior derecho (col. 1): alternar AV (ventana) / AP (proceso) / P (fijo)
            let btn_pin = D2D1_ROUNDED_RECT {
                rect: rect_s(378.0, 25.0, 404.0, 42.0),
                radiusX: sc(4.0),
                radiusY: sc(4.0),
            };
            rt.FillRoundedRectangle(&btn_pin, if snap.hover_pin { br_hover } else { br_card });
            let (pin_label, pin_brush) = if !snap.auto_follow {
                ("P", br_accent)
            } else {
                (
                    snap.auto_mode.badge(),
                    match snap.auto_mode {
                        AutoFollowMode::ActiveWindow => br_fg,
                        AutoFollowMode::Activity => br_muted,
                    },
                )
            };
            draw_str(rt, &self.fmt_btn, pin_label, btn_pin.rect, pin_brush);

            // Col. 2 (408..432): botón Compactar Ahora (disparo directo `/compact`)
            let btn_compact = D2D1_ROUNDED_RECT {
                rect: rect_s(408.0, 6.0, 432.0, 42.0),
                radiusX: sc(4.5),
                radiusY: sc(4.5),
            };
            let active_pressure = snap
                .active
                .map(ChatMetrics::pressure)
                .unwrap_or(PressureLevel::Safe);
            let compact_hot = matches!(
                active_pressure,
                PressureLevel::Warn180K | PressureLevel::Critical200K
            );
            if snap.compact_phase.is_active() {
                let bg_alpha = if snap.pulse_on { 0.30 } else { 0.16 };
                if let Ok(br_bg) =
                    rt.CreateSolidColorBrush(&color_rgba(0x38, 0xBD, 0xF8, bg_alpha), None)
                {
                    rt.FillRoundedRectangle(&btn_compact, &br_bg);
                } else {
                    rt.FillRoundedRectangle(&btn_compact, br_hover);
                }
                if let Ok(br_bd) =
                    rt.CreateSolidColorBrush(&color_rgba(0x38, 0xBD, 0xF8, 0.85), None)
                {
                    rt.DrawRoundedRectangle(&btn_compact, &br_bd, sc(1.0).max(0.75), None);
                }
            } else if compact_hot {
                let bg_alpha = if snap.hover_compact_now { 0.30 } else { 0.16 };
                let bd_alpha = if snap.hover_compact_now { 0.90 } else { 0.60 };
                if let Ok(br_bg) =
                    rt.CreateSolidColorBrush(&color_rgba(0xF9, 0x73, 0x16, bg_alpha), None)
                {
                    rt.FillRoundedRectangle(&btn_compact, &br_bg);
                } else {
                    rt.FillRoundedRectangle(&btn_compact, br_hover);
                }
                if let Ok(br_bd) =
                    rt.CreateSolidColorBrush(&color_rgba(0xF9, 0x73, 0x16, bd_alpha), None)
                {
                    rt.DrawRoundedRectangle(&btn_compact, &br_bd, sc(1.0).max(0.75), None);
                }
            } else {
                rt.FillRoundedRectangle(
                    &btn_compact,
                    if snap.hover_compact_now { br_hover } else { br_card },
                );
                if snap.hover_compact_now
                    && let Ok(br_bd) =
                        rt.CreateSolidColorBrush(&color_rgba(0x94, 0xA3, 0xB8, 0.35), None)
                {
                    rt.DrawRoundedRectangle(&btn_compact, &br_bd, sc(0.9).max(0.75), None);
                }
            }
            draw_compact_now_icon(
                rt,
                sc(420.0),
                sc(24.0),
                snap.compact_phase,
                active_pressure,
                snap.hover_compact_now,
                snap.pulse_on,
            );

            // Col. 3 (436..460): toggle Auto-Compactación 180K (ON/OFF)
            let btn_auto_compact = D2D1_ROUNDED_RECT {
                rect: rect_s(436.0, 6.0, 460.0, 42.0),
                radiusX: sc(4.5),
                radiusY: sc(4.5),
            };
            if snap.auto_compact_180k {
                let bg_alpha = if snap.hover_auto_compact { 0.28 } else { 0.16 };
                let bd_alpha = if snap.hover_auto_compact { 0.88 } else { 0.58 };
                if let Ok(br_bg) =
                    rt.CreateSolidColorBrush(&color_rgba(0x22, 0xC5, 0x5E, bg_alpha), None)
                {
                    rt.FillRoundedRectangle(&btn_auto_compact, &br_bg);
                } else {
                    rt.FillRoundedRectangle(&btn_auto_compact, br_hover);
                }
                if let Ok(br_bd) =
                    rt.CreateSolidColorBrush(&color_rgba(0x22, 0xC5, 0x5E, bd_alpha), None)
                {
                    rt.DrawRoundedRectangle(&btn_auto_compact, &br_bd, sc(1.0).max(0.75), None);
                }
            } else {
                rt.FillRoundedRectangle(
                    &btn_auto_compact,
                    if snap.hover_auto_compact { br_hover } else { br_card },
                );
                if snap.hover_auto_compact
                    && let Ok(br_bd) =
                        rt.CreateSolidColorBrush(&color_rgba(0x94, 0xA3, 0xB8, 0.35), None)
                {
                    rt.DrawRoundedRectangle(&btn_auto_compact, &br_bd, sc(0.9).max(0.75), None);
                }
            }
            draw_auto_compact_icon(
                rt,
                &self.fmt_btn,
                436.0,
                460.0,
                snap.auto_compact_180k,
                snap.hover_auto_compact,
            );

            // Col. 4 (464..488): pincho para fijar/soltar primer plano (TopMost)
            let btn_topmost = D2D1_ROUNDED_RECT {
                rect: rect_s(464.0, 6.0, 488.0, 42.0),
                radiusX: sc(4.5),
                radiusY: sc(4.5),
            };
            if snap.always_on_top {
                let bg_alpha = if snap.hover_topmost { 0.28 } else { 0.16 };
                let border_alpha = if snap.hover_topmost { 0.85 } else { 0.55 };
                if let Ok(br_active_bg) =
                    rt.CreateSolidColorBrush(&color_rgba(0x38, 0xBD, 0xF8, bg_alpha), None)
                {
                    rt.FillRoundedRectangle(&btn_topmost, &br_active_bg);
                } else {
                    rt.FillRoundedRectangle(&btn_topmost, br_hover);
                }
                if let Ok(br_active_border) =
                    rt.CreateSolidColorBrush(&color_rgba(0x38, 0xBD, 0xF8, border_alpha), None)
                {
                    rt.DrawRoundedRectangle(&btn_topmost, &br_active_border, sc(1.0).max(0.75), None);
                }
            } else {
                rt.FillRoundedRectangle(
                    &btn_topmost,
                    if snap.hover_topmost { br_hover } else { br_card },
                );
                if snap.hover_topmost
                    && let Ok(br_idle_border) =
                        rt.CreateSolidColorBrush(&color_rgba(0x94, 0xA3, 0xB8, 0.35), None)
                {
                    rt.DrawRoundedRectangle(&btn_topmost, &br_idle_border, sc(0.9).max(0.75), None);
                }
            }
            draw_pushpin_icon(rt, sc(476.0), sc(24.0), snap.always_on_top, snap.hover_topmost);

            // Barra de progreso inferior (0..límite_real o 0..tope_ag si se excedió el límite real)
            let real_limit = snap.active.map_or(crate::model::RETENTION_LIMIT_TOKENS, |m| m.real_limit_tokens());
            let scale_max = snap
                .active
                .map_or(real_limit as f32, |m| m.scale_max_tokens() as f32);
            let track = D2D1_ROUNDED_RECT {
                rect: rect_s(10.0, 46.0, HUD_BASE_WIDTH_DIP - 10.0, 50.5),
                radiusX: sc(2.2),
                radiusY: sc(2.2),
            };
            rt.FillRoundedRectangle(&track, br_track);

            let track_w = (HUD_BASE_WIDTH_DIP - 20.0).max(1.0);
            let live_tokens = snap.active.map_or(0, |m| m.live_total_tokens());
            if live_tokens > total_tokens {
                let live_frac = (live_tokens as f32 / scale_max).clamp(0.0, 1.0);
                let live_w = (track_w * live_frac).max(4.0);
                let accent_col = br_accent.GetColor();
                if let Ok(br_live) = rt.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        a: 0.42,
                        ..accent_col
                    },
                    None,
                ) {
                    let live_fill = D2D1_ROUNDED_RECT {
                        rect: rect_s(10.0, 46.0, 10.0 + live_w, 50.5),
                        radiusX: sc(2.2),
                        radiusY: sc(2.2),
                    };
                    rt.FillRoundedRectangle(&live_fill, &br_live);
                }
            }
            let frac = (total_tokens as f32 / scale_max).clamp(0.0, 1.0);
            let fill_w = (track_w * frac).max(if total_tokens > 0 { 4.0 } else { 0.0 });
            if fill_w > 0.5 {
                let fill = D2D1_ROUNDED_RECT {
                    rect: rect_s(10.0, 46.0, 10.0 + fill_w, 50.5),
                    radiusX: sc(2.2),
                    radiusY: sc(2.2),
                };
                rt.FillRoundedRectangle(&fill, br_accent);
            }

            // Marca visual del límite real cuando la escala se expandió al tope de Antigravity
            if total_tokens > real_limit {
                let mark_x = 10.0 + track_w * (real_limit as f32 / scale_max);
                rt.FillRectangle(&rect_s(mark_x - 1.0, 44.5, mark_x + 1.0, 52.0), br_fg);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_drawer(
        &self,
        rt: &ID2D1RenderTarget,
        snap: &RenderSnapshot<'_>,
        br_fg: &ID2D1SolidColorBrush,
        br_muted: &ID2D1SolidColorBrush,
        br_accent: &ID2D1SolidColorBrush,
        br_track: &ID2D1SolidColorBrush,
        br_card: &ID2D1SolidColorBrush,
        br_hover: &ID2D1SolidColorBrush,
    ) {
        unsafe {
            // Separador
            rt.FillRectangle(&rect_s(10.0, 56.0, HUD_BASE_WIDTH_DIP - 10.0, 57.5), br_track);

            // Tarjeta de desglose del chat activo
            let detail_card = D2D1_ROUNDED_RECT {
                rect: rect_s(10.0, 62.0, HUD_BASE_WIDTH_DIP - 10.0, 134.0),
                radiusX: sc(6.0),
                radiusY: sc(6.0),
            };
            rt.FillRoundedRectangle(&detail_card, br_card);

            if let Some(m) = snap.active {
                let prof = m.profile();
                let api_str = if prof.api_cap_tokens > 0 {
                    compact_k(prof.api_cap_tokens)
                } else {
                    "?".to_string()
                };
                let col0 = format!(
                    "Modelo: {}  |  Real: {}  |  AG: {}  |  API: {}",
                    m.display_model_name(),
                    compact_k(prof.real_retention_tokens),
                    compact_k(prof.ag_cap_tokens),
                    api_str
                );
                let col1 = format!(
                    "Nuevo: {}  |  Cache: {}",
                    format_thousands(m.input_tokens),
                    format_thousands(m.cache_read_tokens)
                );
                let col2 = format!(
                    "Salida: {}  |  Pasos: {}  |  Ckpt: {}  |  {}",
                    format_thousands(m.output_tokens),
                    m.step_count,
                    m.checkpoint_count,
                    m.pressure_label()
                );
                draw_str(
                    rt,
                    &self.fmt_sub,
                    &col0,
                    rect_s(18.0, 65.0, HUD_BASE_WIDTH_DIP - 18.0, 84.0),
                    br_fg,
                );
                draw_str(
                    rt,
                    &self.fmt_sub,
                    &col1,
                    rect_s(18.0, 86.0, HUD_BASE_WIDTH_DIP - 18.0, 105.0),
                    br_fg,
                );
                draw_str(
                    rt,
                    &self.fmt_sub,
                    &col2,
                    rect_s(18.0, 107.0, HUD_BASE_WIDTH_DIP - 18.0, 126.0),
                    br_muted,
                );
            } else {
                draw_str(
                    rt,
                    &self.fmt_sub,
                    "Abre o envía un mensaje en Antigravity para comenzar a censar.",
                    rect_s(18.0, 82.0, HUD_BASE_WIDTH_DIP - 18.0, 112.0),
                    br_muted,
                );
            }

            draw_str(
                rt,
                &self.fmt_sub,
                "CHATS RECIENTES (clic=Fijar P · AV=Ventana · AP=Agentes):",
                rect_s(12.0, 140.0, HUD_BASE_WIDTH_DIP - 12.0, 156.0),
                br_muted,
            );

            for (idx, chat) in snap.recent.iter().take(6).enumerate() {
                let y = 160.0 + (idx as f32) * 31.0;
                let row_rect = D2D1_ROUNDED_RECT {
                    rect: rect_s(10.0, y, HUD_BASE_WIDTH_DIP - 10.0, y + 27.0),
                    radiusX: sc(5.0),
                    radiusY: sc(5.0),
                };
                let is_selected = snap
                    .active
                    .map(|a| a.conversation_id == chat.conversation_id)
                    .unwrap_or(false);
                let bg_brush = if snap.hover_row == Some(idx) {
                    br_hover
                } else {
                    br_card
                };
                rt.FillRoundedRectangle(&row_rect, bg_brush);

                let row_col = pressure_color(chat.pressure());
                if let Ok(br_row) = rt.CreateSolidColorBrush(&row_col, None) {
                    if is_selected {
                        rt.FillRectangle(&rect_s(10.0, y + 4.0, 13.0, y + 23.0), &br_row);
                    }
                    let name = if !chat.title.is_empty() {
                        format!("{} · {}", chat.title, chat.short_id())
                    } else {
                        format!("Chat {}", chat.short_id())
                    };
                    draw_str(
                        rt,
                        &self.fmt_sub,
                        &name,
                        rect_s(18.0, y + 2.0, HUD_BASE_WIDTH_DIP - 150.0, y + 24.0),
                        if is_selected { br_fg } else { br_muted },
                    );
                    let tok = format!(
                        "{}/{} ({:.0}%)",
                        format_thousands(chat.exact_context_tokens()),
                        compact_k(chat.real_limit_tokens()),
                        chat.retention_percent()
                    );
                    draw_str(
                        rt,
                        &self.fmt_row_num,
                        &tok,
                        rect_s(
                            HUD_BASE_WIDTH_DIP - 148.0,
                            y + 2.0,
                            HUD_BASE_WIDTH_DIP - 18.0,
                            y + 24.0,
                        ),
                        &br_row,
                    );
                }
            }

            let _ = br_accent;
        }
    }
}

/// Mapea el nivel de presión a un color RGB (`D2D1_COLOR_F` y `COLORREF` compatible).
pub fn pressure_color(level: PressureLevel) -> D2D1_COLOR_F {
    match level {
        PressureLevel::Safe => color_rgba(0x22, 0xC5, 0x5E, 1.0),
        PressureLevel::Moderate => color_rgba(0x38, 0xBD, 0xF8, 1.0),
        PressureLevel::Approaching => color_rgba(0xF5, 0x9E, 0x0B, 1.0),
        PressureLevel::Warn180K => color_rgba(0xF9, 0x73, 0x16, 1.0),
        PressureLevel::Critical200K => color_rgba(0xEF, 0x44, 0x44, 1.0),
    }
}

/// Convierte un nivel de presión a `COLORREF` BGR de Win32 para borde DWM / ícono de bandeja.
pub fn pressure_colorref_bgr(level: PressureLevel) -> u32 {
    match level {
        PressureLevel::Safe => 0x005E_C522,
        PressureLevel::Moderate => 0x00F8_BD38,
        PressureLevel::Approaching => 0x000B_9EF5,
        PressureLevel::Warn180K => 0x0016_73F9,
        PressureLevel::Critical200K => 0x0044_44EF,
    }
}

/// Determina en qué zona interactiva cayó un clic dentro del HUD (en DIPs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitZone {
    DragHeader,
    ToggleExpand,
    ToggleAutoPin,
    CompactNow,
    ToggleAutoCompact,
    ToggleTopmost,
    DetailInfo,
    RecentRow(usize),
    None,
}

pub fn hit_test_dip(x: f32, y: f32, expanded: bool, recent_len: usize) -> HitZone {
    if x < 0.0 || y < 0.0 {
        return HitZone::None;
    }
    let bx = x / HUD_SCALE;
    let by = y / HUD_SCALE;
    if by <= HUD_BASE_COLLAPSED_HEIGHT_DIP {
        if (6.0..=42.0).contains(&by) {
            if (464.0..=488.0).contains(&bx) {
                return HitZone::ToggleTopmost;
            }
            if (436.0..=460.0).contains(&bx) {
                return HitZone::ToggleAutoCompact;
            }
            if (408.0..=432.0).contains(&bx) {
                return HitZone::CompactNow;
            }
        }
        if (378.0..=404.0).contains(&bx) {
            if (6.0..=23.0).contains(&by) {
                return HitZone::ToggleExpand;
            }
            if (25.0..=42.0).contains(&by) {
                return HitZone::ToggleAutoPin;
            }
        }
        return HitZone::DragHeader;
    }
    if expanded
        && (62.0..=134.0).contains(&by)
        && (10.0..=HUD_BASE_WIDTH_DIP - 10.0).contains(&bx)
    {
        return HitZone::DetailInfo;
    }
    if expanded && by >= 160.0 {
        let idx = ((by - 160.0) / 31.0).floor() as usize;
        let in_row_y = (by - 160.0) - (idx as f32) * 31.0;
        if idx < recent_len.min(6)
            && in_row_y <= 27.0
            && (10.0..=HUD_BASE_WIDTH_DIP - 10.0).contains(&bx)
        {
            return HitZone::RecentRow(idx);
        }
    }
    HitZone::None
}

/// Dibuja un ícono vectorial de compresión (dos flechas verticales convergiendo hacia una barra central)
/// para el botón de ejecución directa `/compact`.
unsafe fn draw_compact_now_icon(
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    phase: CompactPhase,
    pressure: PressureLevel,
    hovered: bool,
    pulse_on: bool,
) {
    let icon_color = if phase.is_active() {
        if pulse_on {
            color_rgba(0x7D, 0xD3, 0xFC, 1.0)
        } else {
            color_rgba(0x38, 0xBD, 0xF8, 1.0)
        }
    } else if matches!(pressure, PressureLevel::Warn180K | PressureLevel::Critical200K) {
        if hovered {
            color_rgba(0xFD, 0xBA, 0x74, 1.0)
        } else {
            color_rgba(0xFB, 0x92, 0x3C, 1.0)
        }
    } else if hovered {
        color_rgba(0xF1, 0xF5, 0xF9, 1.0)
    } else {
        color_rgba(0x94, 0xA3, 0xB8, 1.0)
    };
    let Ok(br) = (unsafe { rt.CreateSolidColorBrush(&icon_color, None) }) else {
        return;
    };
    let stroke = sc(1.75).max(1.0);
    let bar_stroke = sc(1.9).max(1.0);
    // SAFETY: `rt` activo entre BeginDraw/EndDraw en el hilo UI.
    unsafe {
        // Barra horizontal central
        rt.DrawLine(
            D2D_POINT_2F { x: cx - sc(5.4), y: cy },
            D2D_POINT_2F { x: cx + sc(5.4), y: cy },
            &br,
            bar_stroke,
            None,
        );
        // Flecha superior hacia abajo
        rt.DrawLine(
            D2D_POINT_2F { x: cx, y: cy - sc(9.6) },
            D2D_POINT_2F { x: cx, y: cy - sc(2.6) },
            &br,
            stroke,
            None,
        );
        rt.DrawLine(
            D2D_POINT_2F { x: cx - sc(3.6), y: cy - sc(5.6) },
            D2D_POINT_2F { x: cx, y: cy - sc(2.4) },
            &br,
            stroke,
            None,
        );
        rt.DrawLine(
            D2D_POINT_2F { x: cx + sc(3.6), y: cy - sc(5.6) },
            D2D_POINT_2F { x: cx, y: cy - sc(2.4) },
            &br,
            stroke,
            None,
        );
        // Flecha inferior hacia arriba
        rt.DrawLine(
            D2D_POINT_2F { x: cx, y: cy + sc(9.6) },
            D2D_POINT_2F { x: cx, y: cy + sc(2.6) },
            &br,
            stroke,
            None,
        );
        rt.DrawLine(
            D2D_POINT_2F { x: cx - sc(3.6), y: cy + sc(5.6) },
            D2D_POINT_2F { x: cx, y: cy + sc(2.4) },
            &br,
            stroke,
            None,
        );
        rt.DrawLine(
            D2D_POINT_2F { x: cx + sc(3.6), y: cy + sc(5.6) },
            D2D_POINT_2F { x: cx, y: cy + sc(2.4) },
            &br,
            stroke,
            None,
        );
    }
}

/// Dibuja el ícono del botón Auto-Compactar 180K (`A` + barra indicadora LED verde/gris).
unsafe fn draw_auto_compact_icon(
    rt: &ID2D1RenderTarget,
    fmt_btn: &IDWriteTextFormat,
    left_base: f32,
    right_base: f32,
    enabled: bool,
    hovered: bool,
) {
    let fg_color = if enabled {
        if hovered {
            color_rgba(0x86, 0xEF, 0xAC, 1.0)
        } else {
            color_rgba(0x22, 0xC5, 0x5E, 1.0)
        }
    } else if hovered {
        color_rgba(0xCB, 0xD5, 0xE1, 1.0)
    } else {
        color_rgba(0x64, 0x74, 0x8B, 1.0)
    };
    let led_color = if enabled {
        color_rgba(0x4A, 0xDE, 0x80, 1.0)
    } else {
        color_rgba(0x33, 0x41, 0x55, 1.0)
    };
    // SAFETY: `rt` activo entre BeginDraw/EndDraw en el hilo UI.
    unsafe {
        if let Ok(br_fg) = rt.CreateSolidColorBrush(&fg_color, None) {
            draw_str(
                rt,
                fmt_btn,
                "A",
                rect_s(left_base, 8.0, right_base, 27.0),
                &br_fg,
            );
        }
        if let Ok(br_led) = rt.CreateSolidColorBrush(&led_color, None) {
            let pill = D2D1_ROUNDED_RECT {
                rect: rect_s(left_base + 5.5, 31.0, right_base - 5.5, 35.2),
                radiusX: sc(2.0),
                radiusY: sc(2.0),
            };
            rt.FillRoundedRectangle(&pill, &br_led);
        }
    }
}

/// Dibuja un ícono vectorial nítido de pincho (chincheta) para el botón TopMost:
/// vertical y resaltado cuando está clavado (`pinned == true`), o inclinado y tachado cuando está suelto.
unsafe fn draw_pushpin_icon(
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    pinned: bool,
    hovered: bool,
) {
    let icon_color = if pinned {
        if hovered {
            color_rgba(0x7D, 0xD3, 0xFC, 1.0)
        } else {
            color_rgba(0x38, 0xBD, 0xF8, 1.0)
        }
    } else if hovered {
        color_rgba(0xCB, 0xD5, 0xE1, 1.0)
    } else {
        color_rgba(0x64, 0x74, 0x8B, 1.0)
    };
    let Ok(br_icon) = (unsafe { rt.CreateSolidColorBrush(&icon_color, None) }) else {
        return;
    };

    let angle_rad = if pinned { 0.0_f32 } else { 42.0_f32.to_radians() };
    let (s, c) = angle_rad.sin_cos();
    let transform = Matrix3x2 {
        M11: c,
        M12: s,
        M21: -s,
        M22: c,
        M31: cx,
        M32: cy,
    };

    // SAFETY: `rt` es un ID2D1RenderTarget activo entre BeginDraw/EndDraw en el hilo UI.
    unsafe {
        let mut prev_transform = Matrix3x2::default();
        rt.GetTransform(&mut prev_transform);
        rt.SetTransform(&transform);

        // Cabeza superior del pincho
        let cap = D2D1_ROUNDED_RECT {
            rect: rect_s(-3.6, -7.2, 3.6, -5.0),
            radiusX: sc(1.0),
            radiusY: sc(1.0),
        };
        rt.FillRoundedRectangle(&cap, &br_icon);

        // Cuerpo cilíndrico
        rt.FillRectangle(&rect_s(-2.2, -5.2, 2.2, -0.4), &br_icon);

        // Base ancha / collar
        let flange = D2D1_ROUNDED_RECT {
            rect: rect_s(-4.8, -0.6, 4.8, 1.7),
            radiusX: sc(1.0),
            radiusY: sc(1.0),
        };
        rt.FillRoundedRectangle(&flange, &br_icon);

        // Aguja / punta
        rt.DrawLine(
            D2D_POINT_2F { x: 0.0, y: sc(1.6) },
            D2D_POINT_2F { x: 0.0, y: sc(5.8) },
            &br_icon,
            sc(1.9).max(0.85),
            None,
        );
        rt.DrawLine(
            D2D_POINT_2F { x: 0.0, y: sc(5.2) },
            D2D_POINT_2F { x: 0.0, y: sc(7.6) },
            &br_icon,
            sc(1.1).max(0.65),
            None,
        );

        rt.SetTransform(&prev_transform);

        // Línea diagonal de "desactivado" cuando el pincho está suelto
        if !pinned {
            let halo_col = if hovered {
                color_rgba(0x23, 0x2D, 0x3F, 1.0)
            } else {
                color_rgba(0x16, 0x1D, 0x29, 1.0)
            };
            let diag = sc(6.0);
            if let Ok(br_halo) = rt.CreateSolidColorBrush(&halo_col, None) {
                rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - diag,
                        y: cy - diag,
                    },
                    D2D_POINT_2F {
                        x: cx + diag,
                        y: cy + diag,
                    },
                    &br_halo,
                    sc(3.2).max(1.6),
                    None,
                );
            }
            rt.DrawLine(
                D2D_POINT_2F {
                    x: cx - diag,
                    y: cy - diag,
                },
                D2D_POINT_2F {
                    x: cx + diag,
                    y: cy + diag,
                },
                &br_icon,
                sc(1.5).max(0.85),
                None,
            );
        }
    }
}

fn resize_hwnd_target(target: &mut Option<ID2D1HwndRenderTarget>, width_px: u32, height_px: u32) {
    if let Some(t) = target {
        let size = D2D_SIZE_U {
            width: width_px.max(1),
            height: height_px.max(1),
        };
        // SAFETY: `t` es un ID2D1HwndRenderTarget válido en el hilo UI.
        unsafe {
            if t.Resize(&size).is_err() {
                *target = None;
            }
        }
    }
}

fn ensure_hwnd_target(
    factory: &ID2D1Factory,
    target_slot: &mut Option<ID2D1HwndRenderTarget>,
    hwnd: HWND,
) -> windows::core::Result<ID2D1HwndRenderTarget> {
    if let Some(t) = target_slot {
        return Ok(t.clone());
    }
    // SAFETY: `hwnd` es válido; se crea render target asociado al área cliente actual.
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let width = (rc.right - rc.left).max(1) as u32;
        let height = (rc.bottom - rc.top).max(1) as u32;

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 0.0,
            dpiY: 0.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: Default::default(),
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let target = factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
        *target_slot = Some(target.clone());
        Ok(target)
    }
}

fn create_measured_layout(
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_width: f32,
) -> windows::core::Result<(IDWriteTextLayout, DWRITE_TEXT_METRICS)> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: Creación y medición estándar de `IDWriteTextLayout` en hilo UI.
    unsafe {
        let layout = dwrite.CreateTextLayout(&wide, fmt, max_width, 400.0)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        Ok((layout, metrics))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn make_format(
    dwrite: &IDWriteFactory,
    family: &str,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size: f32,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    para_align: DWRITE_PARAGRAPH_ALIGNMENT,
    wrap: DWRITE_WORD_WRAPPING,
) -> windows::core::Result<IDWriteTextFormat> {
    let family_w: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let locale_w: Vec<u16> = "es-ES".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Punteros UTF-16 terminados en NUL válidos durante la llamada.
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            windows::core::PCWSTR(family_w.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            windows::core::PCWSTR(locale_w.as_ptr()),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(para_align)?;
        fmt.SetWordWrapping(wrap)?;
        Ok(fmt)
    }
}

unsafe fn draw_str(
    rt: &ID2D1RenderTarget,
    fmt: &IDWriteTextFormat,
    text: &str,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: `wide` permanece vivo durante `DrawText`.
    unsafe {
        rt.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn color_rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

fn rect_f(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        hit_test_dip, HitZone, HUD_COLLAPSED_HEIGHT_DIP, HUD_EXPANDED_HEIGHT_DIP, HUD_SCALE,
        HUD_WIDTH_DIP,
    };

    #[test]
    fn hit_test_distinguishes_header_buttons_and_topmost_pin() {
        assert_eq!(HUD_WIDTH_DIP, 310.0);
        assert_eq!(HUD_COLLAPSED_HEIGHT_DIP, 33.75);
        assert_eq!(HUD_EXPANDED_HEIGHT_DIP, 222.5);

        let s = HUD_SCALE;
        assert_eq!(hit_test_dip(390.0 * s, 14.0 * s, false, 0), HitZone::ToggleExpand);
        assert_eq!(hit_test_dip(390.0 * s, 34.0 * s, false, 0), HitZone::ToggleAutoPin);
        assert_eq!(hit_test_dip(420.0 * s, 24.0 * s, false, 0), HitZone::CompactNow);
        assert_eq!(hit_test_dip(448.0 * s, 24.0 * s, false, 0), HitZone::ToggleAutoCompact);
        assert_eq!(hit_test_dip(476.0 * s, 14.0 * s, false, 0), HitZone::ToggleTopmost);
        assert_eq!(hit_test_dip(476.0 * s, 36.0 * s, false, 0), HitZone::ToggleTopmost);
        assert_eq!(hit_test_dip(406.0 * s, 20.0 * s, false, 0), HitZone::DragHeader);
        assert_eq!(hit_test_dip(120.0 * s, 20.0 * s, false, 0), HitZone::DragHeader);
        assert_eq!(
            hit_test_dip(HUD_WIDTH_DIP - 8.0, 80.0 * s, true, 3),
            HitZone::DetailInfo
        );
        assert_eq!(
            hit_test_dip(HUD_WIDTH_DIP - 8.0, 170.0 * s, true, 3),
            HitZone::RecentRow(0)
        );
    }
}
