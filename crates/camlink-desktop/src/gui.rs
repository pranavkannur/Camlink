use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use camlink_protocol::{CONTROL_PORT, VIDEO_PORT, VideoProfile};
use gpui::{
    App, Bounds, Context, FontWeight, ImageSource, ObjectFit, QuitMode, Render, RenderImage,
    Task, Window, WindowBounds, WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame, ImageBuffer, Rgba};
use qrcode::{Color, QrCode};
use tokio::sync::{mpsc, watch};

use crate::network::detect_lan_ip;
use crate::preview::PreviewFrame;
use crate::state::{AppStatus, UiCommand};
use crate::theme;

pub struct CamLinkApp {
    preview_rx: watch::Receiver<Option<Arc<PreviewFrame>>>,
    preview_enabled: Arc<AtomicBool>,
    status_rx: watch::Receiver<AppStatus>,
    status: AppStatus,
    ui_tx: mpsc::UnboundedSender<UiCommand>,
    pending_frame: Option<Arc<PreviewFrame>>,
    current_image: Option<Arc<RenderImage>>,
    show_qr: bool,
    lan_ip: String,
    qr_image: Option<Arc<RenderImage>>,
    _poller: Task<()>,
}

impl CamLinkApp {
    fn new(
        preview_rx: watch::Receiver<Option<Arc<PreviewFrame>>>,
        preview_enabled: Arc<AtomicBool>,
        status_rx: watch::Receiver<AppStatus>,
        ui_tx: mpsc::UnboundedSender<UiCommand>,
        cx: &mut Context<Self>,
    ) -> Self {
        let lan_ip = detect_lan_ip();
        let qr_payload = format!("camlink://{lan_ip}:{CONTROL_PORT}?video={VIDEO_PORT}");
        let qr_image = build_qr_image(&qr_payload);
        let status = status_rx.borrow().clone();

        let _poller = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let updated = this.update(cx, |this, cx| {
                    let mut dirty = false;

                    if this.preview_rx.has_changed().unwrap_or(false) {
                        let frame = this.preview_rx.borrow_and_update().clone();
                        if frame.is_some() {
                            this.pending_frame = frame;
                            dirty = true;
                        }
                    }

                    if this.status_rx.has_changed().unwrap_or(false) {
                        this.status = this.status_rx.borrow_and_update().clone();
                        dirty = true;
                    }

                    if dirty {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });

        Self {
            preview_rx,
            preview_enabled,
            status_rx,
            status,
            ui_tx,
            pending_frame: None,
            current_image: None,
            show_qr: false,
            lan_ip,
            qr_image,
            _poller,
        }
    }
}

impl Render for CamLinkApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(frame) = self.pending_frame.take()
            && let Some(buf) = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(
                frame.width,
                frame.height,
                frame.bgra.clone(),
            )
        {
            let next_img = Arc::new(RenderImage::new(vec![Frame::new(buf)]));
            if let Some(old_img) = self.current_image.replace(next_img) {
                cx.drop_image(old_img, Some(window));
            }
        }

        let is_preview_on = self.preview_enabled.load(Ordering::Relaxed);
        let is_connected = self.status.connected_device.is_some();
        let status_color = if is_connected { theme::PRIMARY } else { theme::TERTIARY };
        let status_label = match &self.status.connected_device {
            Some(name) => format!("LIVE • {name}"),
            None => "WAITING".to_string(),
        };

        let presets = [
            ("1080p60", VideoProfile::P1080_60),
            ("1080p30", VideoProfile::P1080_30),
            ("720p60", VideoProfile::P720_60),
            ("720p30", VideoProfile::P720_30),
        ];

        div()
            .flex()
            .flex_col()
            .size_full()
            .justify_between()
            .p_5()
            .gap_3()
            .bg(rgb(theme::BG))
            .text_color(rgb(theme::TEXT))
            // Header
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("CamLink"))
                            .child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(2.))
                                    .rounded_sm()
                                    .bg(rgb(theme::SURFACE))
                                    .border_1()
                                    .border_color(rgb(theme::BORDER))
                                    .text_color(rgb(if self.status.v4l2_ready {
                                        theme::SECONDARY
                                    } else {
                                        theme::TERTIARY
                                    }))
                                    .child(if self.status.v4l2_ready {
                                        "/dev/video10"
                                    } else {
                                        "NO V4L2 (PREVIEW)"
                                    }),
                            )
                            .when(self.status.fps > 0 || self.status.mbps > 0.0, |el| {
                                el.child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_xs()
                                        .text_color(rgb(theme::SECONDARY))
                                        .child(format!(
                                            "{} fps • {:.1} Mbps",
                                            self.status.fps, self.status.mbps
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .font_family("JetBrains Mono")
                            .text_xs()
                            .px_2()
                            .py(px(3.))
                            .rounded_sm()
                            .bg(rgb(theme::SURFACE))
                            .border_1()
                            .border_color(rgb(theme::BORDER))
                            .text_color(rgb(status_color))
                            .child(status_label),
                    ),
            )
            // Center: Preview or QR Card
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(theme::SURFACE))
                    .border_1()
                    .border_color(rgb(theme::BORDER))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(if self.show_qr {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .when_some(self.qr_image.clone(), |el, qr| {
                                el.child(img(ImageSource::Render(qr)).size(px(190.)).rounded_sm())
                            })
                            .child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .text_color(rgb(theme::SECONDARY))
                                    .child(format!(
                                        "camlink://{}:{}",
                                        self.lan_ip, CONTROL_PORT
                                    )),
                            )
                            .when_some(self.status.usb_note.clone(), |el, note| {
                                el.child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_xs()
                                        .text_color(rgb(theme::PRIMARY))
                                        .child(note),
                                )
                            })
                            .when_some(self.status.wifi_warning.clone(), |el, warn| {
                                el.child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_xs()
                                        .text_color(rgb(theme::TERTIARY))
                                        .child(warn),
                                )
                            })
                            .into_any_element()
                    } else {
                        match (&self.current_image, is_preview_on) {
                            (Some(image), true) => img(ImageSource::Render(image.clone()))
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .into_any_element(),
                            (_, false) => div()
                                .font_family("JetBrains Mono")
                                .text_xs()
                                .text_color(rgb(theme::TERTIARY))
                                .child("PREVIEW PAUSED — VIRTUAL CAM ACTIVE")
                                .into_any_element(),
                            (None, true) => div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_xs()
                                        .text_color(rgb(theme::MUTED))
                                        .child(format!(
                                            "WAITING FOR STREAM • {}:{}",
                                            self.lan_ip, CONTROL_PORT
                                        )),
                                )
                                .when_some(self.status.wifi_warning.clone(), |el, warn| {
                                    el.child(
                                        div()
                                            .font_family("JetBrains Mono")
                                            .text_xs()
                                            .text_color(rgb(theme::TERTIARY))
                                            .child(warn),
                                    )
                                })
                                .into_any_element(),
                        }
                    }),
            )
            // Minimal Control Bar
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div().flex().items_center().gap_1().children(presets.into_iter().map(
                            |(label, profile)| {
                                let is_active = self.status.active_profile.width == profile.width
                                    && self.status.active_profile.height == profile.height
                                    && self.status.active_profile.fps == profile.fps;
                                let supported = self.status.supported_profiles.is_empty()
                                    || self.status.supported_profiles.iter().any(|p| {
                                        p.width == profile.width
                                            && p.height == profile.height
                                            && p.fps == profile.fps
                                    });

                                div()
                                    .id(label)
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if is_active {
                                        theme::PRIMARY
                                    } else {
                                        theme::SURFACE
                                    }))
                                    .text_color(rgb(if is_active {
                                        theme::DARK_TEXT
                                    } else if supported {
                                        theme::TEXT
                                    } else {
                                        theme::MUTED
                                    }))
                                    .border_1()
                                    .border_color(rgb(if is_active {
                                        theme::PRIMARY
                                    } else {
                                        theme::BORDER
                                    }))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, _| {
                                        if supported {
                                            let _ = this.ui_tx.send(UiCommand::SetProfile(profile));
                                        }
                                    }))
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .id("cycle-bitrate")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if self.status.bitrate_kbps >= 20_000 {
                                        theme::SURFACE_ALT
                                    } else {
                                        theme::SURFACE
                                    }))
                                    .border_1()
                                    .border_color(rgb(if self.status.bitrate_kbps >= 20_000 {
                                        theme::SECONDARY
                                    } else {
                                        theme::BORDER
                                    }))
                                    .text_color(rgb(if self.status.bitrate_kbps >= 20_000 {
                                        theme::SECONDARY
                                    } else {
                                        theme::TEXT
                                    }))
                                    .child(format!("{}M", self.status.bitrate_kbps / 1000))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let _ = this.ui_tx.send(UiCommand::CycleBitrate);
                                    })),
                            )
                            .child(
                                div()
                                    .id("flip-cam")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(theme::SURFACE))
                                    .border_1()
                                    .border_color(rgb(theme::BORDER))
                                    .child("Flip")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let _ = this.ui_tx.send(UiCommand::SwitchCamera);
                                    })),
                            )
                            .child(
                                div()
                                    .id("rotate-cam")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if self.status.rotation_deg > 0 {
                                        theme::SURFACE_ALT
                                    } else {
                                        theme::SURFACE
                                    }))
                                    .border_1()
                                    .border_color(rgb(if self.status.rotation_deg > 0 {
                                        theme::SECONDARY
                                    } else {
                                        theme::BORDER
                                    }))
                                    .child(format!("{}°", self.status.rotation_deg))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let _ = this.ui_tx.send(UiCommand::CycleRotation);
                                    })),
                            )
                            .child(
                                div()
                                    .id("mirror-cam")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if self.status.mirror {
                                        theme::SURFACE_ALT
                                    } else {
                                        theme::SURFACE
                                    }))
                                    .border_1()
                                    .border_color(rgb(if self.status.mirror {
                                        theme::SECONDARY
                                    } else {
                                        theme::BORDER
                                    }))
                                    .child("Mirror")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let _ = this.ui_tx.send(UiCommand::ToggleMirror);
                                    })),
                            )
                            .child(
                                div()
                                    .id("usb-adb")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(theme::SURFACE))
                                    .border_1()
                                    .border_color(rgb(theme::BORDER))
                                    .text_color(rgb(theme::SECONDARY))
                                    .child("USB")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        let _ = this.ui_tx.send(UiCommand::SetupUsb);
                                    })),
                            )
                            .child(
                                div()
                                    .id("toggle-qr")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .px_2()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if self.show_qr {
                                        theme::SURFACE_ALT
                                    } else {
                                        theme::SURFACE
                                    }))
                                    .border_1()
                                    .border_color(rgb(theme::BORDER))
                                    .child(if self.show_qr { "Video" } else { "QR" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_qr = !this.show_qr;
                                        if this.show_qr {
                                            let latest_ip = detect_lan_ip();
                                            if latest_ip != this.lan_ip {
                                                this.lan_ip = latest_ip;
                                                let qr_payload = format!(
                                                    "camlink://{}:{}?video={VIDEO_PORT}",
                                                    this.lan_ip, CONTROL_PORT
                                                );
                                                this.qr_image = build_qr_image(&qr_payload);
                                            }
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("toggle-preview")
                                    .font_family("JetBrains Mono")
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .px_3()
                                    .py(px(5.))
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(rgb(if is_preview_on {
                                        theme::PRIMARY
                                    } else {
                                        theme::SURFACE_ALT
                                    }))
                                    .text_color(rgb(if is_preview_on {
                                        theme::DARK_TEXT
                                    } else {
                                        theme::TEXT
                                    }))
                                    .border_1()
                                    .border_color(rgb(if is_preview_on {
                                        theme::PRIMARY
                                    } else {
                                        theme::BORDER
                                    }))
                                    .child(if is_preview_on { "Pause" } else { "Preview" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next = !this.preview_enabled.load(Ordering::Relaxed);
                                        this.preview_enabled.store(next, Ordering::Relaxed);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }
}

fn build_qr_image(text: &str) -> Option<Arc<RenderImage>> {
    let code = QrCode::new(text.as_bytes()).ok()?;
    let n = code.width();
    let quiet = 2usize;
    let scale = 6usize;
    let img_size = (n + quiet * 2) * scale;
    let mut bgra = vec![255u8; img_size * img_size * 4];

    for y in 0..n {
        for x in 0..n {
            if code[(x, y)] == Color::Dark {
                for sy in 0..scale {
                    for sx in 0..scale {
                        let px_x = (x + quiet) * scale + sx;
                        let px_y = (y + quiet) * scale + sy;
                        let idx = (px_y * img_size + px_x) * 4;
                        bgra[idx..idx + 4].copy_from_slice(&[0x0F, 0x0A, 0x09, 255]);
                    }
                }
            }
        }
    }

    let buf = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(img_size as u32, img_size as u32, bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buf)])))
}

pub fn run_gui(
    preview_rx: watch::Receiver<Option<Arc<PreviewFrame>>>,
    preview_enabled: Arc<AtomicBool>,
    status_rx: watch::Receiver<AppStatus>,
    ui_tx: mpsc::UnboundedSender<UiCommand>,
) {
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(860.), px(540.)), cx);
            cx.open_window(
                WindowOptions::default().window_bounds(WindowBounds::Windowed(bounds)),
                move |_, cx| {
                    cx.new(|cx| {
                        CamLinkApp::new(preview_rx, preview_enabled, status_rx, ui_tx, cx)
                    })
                },
            )
            .expect("failed to open GPUI window");
            cx.activate(true);
        });
}