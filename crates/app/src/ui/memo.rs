//! Voice messages on screen (core/memo.rs, voice/memo.rs): the composer's
//! bar while one is recorded and before it goes, and the bubble that plays
//! one in a conversation, both with the shape of its sound.

use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Frame, Id, Margin, Rect, Response, Sense, Stroke,
    Ui, Vec2, pos2, vec2,
};

use super::Acts;
use super::widgets::{self, Ib};
use crate::core::Core;
use crate::core::memo::{Memo, Stage};
use crate::icons::Icon;
use crate::media::{self, Status};
use crate::model::{Attachment, VoiceNote};
use crate::t;
use crate::theme::{self, *};

/// The composer's buttons, the gap between them and the height of its line
/// of text, as chat.rs `input_line` has them: the bar takes the line's
/// place without the composer changing size.
const BUTTON: f32 = 34.0;
const GAP: f32 = 4.0;
const ROW: f32 = 36.0;

/// Each bar of a shape, and from one bar to the next.
const BAR_W: f32 = 3.0;
const BAR_STEP: f32 = 5.0;

/// The room for a time ("12:34").
const TIME_W: f32 = 44.0;

/// The widest a voice message gets in a conversation.
const BUBBLE_W: f32 = 340.0;

/// The composer's line while its conversation has a voice message. The
/// bin on the left and the arrow that sends on the right; between them,
/// while it records, the time and the sound as it comes in (the newest on
/// the right) and the square that stops; once recorded, play, its shape (a
/// click plays from there) and its time.
pub(super) fn bar(ui: &mut Ui, core: &Core, memo: &Memo, acts: &mut Acts) {
    Frame::new()
        .inner_margin(Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let full = ui.available_rect_before_wrap();
            let row = Rect::from_min_size(full.min, vec2(full.width(), ROW));
            ui.advance_cursor_after_rect(row);
            let at = |x: f32, w: f32| {
                Rect::from_min_size(pos2(x, row.center().y - BUTTON / 2.0), vec2(w, BUTTON))
            };
            let bin = button(
                ui,
                at(row.left(), BUTTON),
                Icon::Trash,
                Ib::Bare,
                t!("memo.discard"),
            );
            crate::smoke::target(|| "voz:apagar".to_owned(), bin.rect);
            if bin.clicked() {
                acts.later(Core::cancel_memo);
            }
            let send = button(
                ui,
                at(row.right() - BUTTON, BUTTON),
                Icon::Send,
                Ib::On,
                t!("memo.send"),
            );
            crate::smoke::target(|| "voz:enviar".to_owned(), send.rect);
            if send.clicked() {
                acts.later(Core::send_memo);
            }
            let left = row.left() + BUTTON + 2.0 * GAP;
            let right = row.right() - BUTTON - 2.0 * GAP;
            match &memo.stage {
                Stage::Recording {
                    recorder, stopping, ..
                } => {
                    let live = &recorder.live;
                    // The red dot, breathing while the microphone is on,
                    // and the time.
                    let mid = row.center().y;
                    let breath = if *stopping {
                        1.0
                    } else {
                        let t = ui.input(|i| i.time);
                        0.55 + 0.45 * (t * std::f64::consts::PI).cos().abs() as f32
                    };
                    ui.painter().circle_filled(
                        pos2(left + 6.0, mid),
                        5.0,
                        DANGER.gamma_multiply(breath),
                    );
                    let time = media::clock(f64::from(live.ms()) / 1000.0);
                    ui.painter().text(
                        pos2(left + 18.0, mid),
                        Align2::LEFT_CENTER,
                        time,
                        theme::small(),
                        TEXT(),
                    );
                    let stop = button(
                        ui,
                        at(right - BUTTON, BUTTON),
                        Icon::Stop,
                        Ib::Bare,
                        t!("memo.stop"),
                    );
                    crate::smoke::target(|| "voz:parar".to_owned(), stop.rect);
                    if stop.clicked() {
                        acts.later(Core::stop_memo);
                    }
                    let sound = Rect::from_x_y_ranges(
                        left + 18.0 + TIME_W..=right - BUTTON - 2.0 * GAP,
                        row.y_range(),
                    )
                    .shrink2(vec2(0.0, 5.0));
                    let n = (sound.width() / BAR_STEP).max(0.0) as usize;
                    coming_in(ui, sound, &live.last(n));
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
                Stage::Ready(file) => {
                    let key = memo.key().unwrap_or_default();
                    let player = core.media.peek(&key);
                    let playing = player.is_some_and(media::Player::playing);
                    let (icon, style, tip) = if playing {
                        (Icon::Pause, Ib::On, t!("player.pause"))
                    } else {
                        (Icon::Play, Ib::Normal, t!("memo.listen"))
                    };
                    let play = button(ui, at(left, BUTTON), icon, style, tip);
                    crate::smoke::target(|| "voz:ouvir".to_owned(), play.rect);
                    if play.clicked() {
                        acts.later(Core::play_memo);
                    }
                    let voice = file.voice.clone().unwrap_or_default();
                    let (heard, time) = progress(player, voice.ms);
                    ui.painter().text(
                        pos2(right, row.center().y),
                        Align2::RIGHT_CENTER,
                        time,
                        theme::small(),
                        MUTED(),
                    );
                    let sound = Rect::from_x_y_ranges(
                        left + BUTTON + 2.0 * GAP..=right - TIME_W - GAP,
                        row.y_range(),
                    )
                    .shrink2(vec2(0.0, 5.0));
                    let id = Id::unique(("gravacao", &key));
                    if let Some(f) = shape(ui, sound, id, &voice.wave, heard, "voz:onda") {
                        acts.later(move |c| c.play_memo_at(f));
                    }
                    if playing {
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    }
                }
            }
        });
}

/// A voice message in a conversation: play (turning while it starts to
/// come down), the shape of its sound (what was heard in the accent; a
/// click plays from there), its time and the download button.
pub(super) fn bubble(ui: &mut Ui, core: &Core, a: &Attachment, v: &VoiceNote, acts: &mut Acts) {
    let width = ui.available_width().min(BUBBLE_W);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover());
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_MD),
        BG1(),
        Stroke::new(1.0, BG4()),
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(10.0, 8.0));
    let mid = inner.center().y;
    let player = core.media.peek(&a.url);
    let status = player.map(media::Player::status);
    let playing = status == Some(Status::Playing);
    let play = Rect::from_center_size(pos2(inner.left() + 18.0, mid), Vec2::splat(36.0));
    if status == Some(Status::Loading) {
        ui.put(
            Rect::from_center_size(play.center(), Vec2::splat(20.0)),
            egui::Spinner::new().size(20.0).color(MUTED()),
        );
    } else {
        let (icon, style, tip) = match &status {
            Some(Status::Playing) => (Icon::Pause, Ib::On, t!("player.pause")),
            Some(Status::Failed(_)) => (Icon::Play, Ib::Normal, t!("memo.cant_play")),
            _ => (Icon::Play, Ib::Normal, t!("player.play")),
        };
        let resp = button(ui, play, icon, style, tip);
        crate::smoke::target(|| "voz-tocar".to_owned(), resp.rect);
        if resp.clicked() {
            super::player::toggle(acts, a);
        }
    }
    let save = Rect::from_center_size(pos2(inner.right() - 14.0, mid), Vec2::splat(28.0));
    let mut at = ui.new_child(egui::UiBuilder::new().max_rect(save));
    super::chat::download_button(&mut at, core, a, 28.0, acts);
    let (heard, time) = progress(player, v.ms);
    let time_right = save.left() - 6.0;
    ui.painter().text(
        pos2(time_right, mid),
        Align2::RIGHT_CENTER,
        time,
        theme::tiny(),
        MUTED(),
    );
    let sound = Rect::from_x_y_ranges(
        play.right() + 10.0..=time_right - TIME_W,
        inner.top() + 4.0..=inner.bottom() - 4.0,
    );
    let id = Id::unique(("voz", &a.url));
    if let Some(f) = shape(ui, sound, id, &v.wave, heard, "voz-onda") {
        let a = a.clone();
        acts.later(move |c| c.play_voice_at(&a, f));
    }
    if playing {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }
}

/// A square icon button at `rect`.
fn button(ui: &mut Ui, rect: Rect, icon: Icon, style: Ib, tip: &str) -> Response {
    let mut at = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    widgets::icon_button(&mut at, icon, rect.width(), style, tip)
}

/// How much of a recording `ms` long was heard (0 to 1), and the time to
/// show: where the player is while it plays or waits paused, else the
/// whole length.
fn progress(player: Option<&media::Player>, ms: u32) -> (f32, String) {
    let length = f64::from(ms) / 1000.0;
    match player {
        Some(p) if !matches!(p.status(), Status::Ended | Status::Failed(_)) => {
            let total = p.duration().unwrap_or(length).max(0.001);
            let at = p.position();
            ((at / total).clamp(0.0, 1.0) as f32, media::clock(at))
        }
        _ => (0.0, media::clock(length)),
    }
}

/// The shape of a recording across `rect`, `heard` of it (0 to 1) in the
/// accent. A click or a drag on it says where to play from (0 to 1).
fn shape(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    wave: &[u8],
    heard: f32,
    target: &'static str,
) -> Option<f32> {
    if rect.width() < BAR_STEP {
        return None;
    }
    let resp = ui
        .interact(rect, id, Sense::click_and_drag())
        .on_hover_cursor(CursorIcon::PointingHand);
    crate::smoke::target(|| target.to_owned(), rect);
    let n = ((rect.width() - BAR_W) / BAR_STEP).floor() as usize + 1;
    let painter = ui.painter_at(rect);
    for (i, h) in fit(wave, n).into_iter().enumerate() {
        let color = if (i as f32 + 0.5) / n as f32 <= heard {
            ACCENT()
        } else {
            FAINT()
        };
        let x = rect.left() + i as f32 * BAR_STEP;
        paint_bar(&painter, x, rect, h, color);
    }
    let at = resp.interact_pointer_pos();
    if resp.clicked() || resp.dragged() {
        return at.map(|p| ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
    }
    None
}

/// The sound as it comes in (0 to 1 each, the newest last), from the right
/// edge of `rect` back; dots where nothing came yet.
fn coming_in(ui: &Ui, rect: Rect, levels: &[f32]) {
    let painter = ui.painter_at(rect);
    let n = (rect.width() / BAR_STEP) as usize;
    for i in 0..n {
        let x = rect.right() - BAR_W - i as f32 * BAR_STEP;
        match levels.len().checked_sub(i + 1).map(|k| levels[k]) {
            Some(h) => paint_bar(&painter, x, rect, h, ACCENT()),
            None => paint_bar(&painter, x, rect, 0.0, BG4()),
        }
    }
}

/// One bar at `x`, `h` (0 to 1) of `rect`'s height, centred on it, never
/// shorter than a dot.
fn paint_bar(painter: &egui::Painter, x: f32, rect: Rect, h: f32, color: Color32) {
    let height = (rect.height() * h.clamp(0.0, 1.0)).max(BAR_W);
    let bar = Rect::from_min_size(pos2(x, rect.center().y - height / 2.0), vec2(BAR_W, height));
    painter.rect_filled(bar, CornerRadius::same(1), color);
}

/// `wave` (0 to 255 each) as `n` bars (0 to 1): each the loudest of its
/// stretch, or the points drawn out between them when there are fewer
/// points than bars. Measured against its own loudest, so a quiet
/// recording shows its shape too.
fn fit(wave: &[u8], n: usize) -> Vec<f32> {
    let len = wave.len();
    if len == 0 {
        return vec![0.0; n];
    }
    let raw: Vec<f32> = (0..n)
        .map(|i| {
            if len >= n {
                let from = i * len / n;
                let to = ((i + 1) * len / n).max(from + 1);
                f32::from(wave[from..to].iter().copied().max().unwrap_or(0))
            } else {
                let at = ((i as f32 + 0.5) * len as f32 / n as f32 - 0.5).max(0.0);
                let a = (at.floor() as usize).min(len - 1);
                let b = (a + 1).min(len - 1);
                let t = at - a as f32;
                f32::from(wave[a]) * (1.0 - t) + f32::from(wave[b]) * t
            }
        })
        .collect();
    // A silent recording stays flat rather than drawing its hiss tall.
    let top = raw.iter().copied().fold(0.0, f32::max).max(64.0);
    raw.into_iter().map(|v| v / top).collect()
}
