//! A board of tasks (core/tasks.rs), as Microsoft Planner draws one: its
//! columns of cards, side by side, grouped by column, progress, priority,
//! due date or person; and a task's window, with everything a task has.

use std::sync::Arc;
use std::time::Instant;

use chrono::{Datelike, Local, NaiveDate};
use egui::{
    Align, Align2, Checkbox, Color32, ComboBox, CornerRadius, CursorIcon, Frame, Galley, Id, Key,
    LayerId, Layout, Margin, Order, Rect, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextEdit,
    Ui, Vec2, pos2, vec2,
};

use super::Acts;
use super::widgets::{self, Button, Ib};
use crate::core::tasks::{
    Board, BoardUi, DateField, Group, ItemSeal, SETTINGS, TaskDialog, TaskItem, date_of,
};
use crate::core::{Action, Core, Pop, PopKind};
use crate::e2e::tasks::{self as sealed, Check, ItemBody};
use crate::icons::{self, Icon};
use crate::model::*;
use crate::theme::{self, *};
use crate::{t, tf};

/// A column's width, and the room around a card's insides.
const COL_W: f32 = 284.0;
const PAD: f32 = 10.0;

/// Planner's 25 label colours, in its order.
const LABEL_COLORS: [Color32; sealed::LABELS] = [
    Color32::from_rgb(0xe8, 0x60, 0x8a),
    Color32::from_rgb(0xe5, 0x48, 0x4d),
    Color32::from_rgb(0xf5, 0xc5, 0x18),
    Color32::from_rgb(0x4c, 0xaf, 0x50),
    Color32::from_rgb(0x3b, 0x82, 0xf6),
    Color32::from_rgb(0x8b, 0x5c, 0xf6),
    Color32::from_rgb(0xb7, 0x79, 0x1f),
    Color32::from_rgb(0xa3, 0xd3, 0x3c),
    Color32::from_rgb(0x22, 0xc5, 0xc5),
    Color32::from_rgb(0x8b, 0x8f, 0x98),
    Color32::from_rgb(0xb8, 0xbe, 0xc7),
    Color32::from_rgb(0x8d, 0x5a, 0x3b),
    Color32::from_rgb(0xb0, 0x26, 0x4d),
    Color32::from_rgb(0xf0, 0x8a, 0x24),
    Color32::from_rgb(0xf4, 0xa5, 0x82),
    Color32::from_rgb(0xe3, 0xa0, 0x08),
    Color32::from_rgb(0x8f, 0xd6, 0x94),
    Color32::from_rgb(0x2f, 0x6b, 0x3a),
    Color32::from_rgb(0x13, 0x8a, 0x8a),
    Color32::from_rgb(0x7c, 0xc4, 0xf5),
    Color32::from_rgb(0x1e, 0x3a, 0x8a),
    Color32::from_rgb(0xb3, 0x9d, 0xdb),
    Color32::from_rgb(0x7b, 0x2d, 0x6b),
    Color32::from_rgb(0xcf, 0xd3, 0xda),
    Color32::from_rgb(0x4b, 0x51, 0x60),
];

fn label_color(i: u8) -> Color32 {
    LABEL_COLORS
        .get(usize::from(i))
        .copied()
        .unwrap_or(LABEL_COLORS[9])
}

/// A label's name: the one the board gave it, or its colour's.
fn label_name(names: &[String], i: u8) -> String {
    match names.get(usize::from(i)) {
        Some(n) if !n.is_empty() => n.clone(),
        _ => crate::lang::lookup(&format!("tasks.color.{i}"))
            .unwrap_or("")
            .to_owned(),
    }
}

/// Dark ink on a light colour, white on a dark one.
fn ink_on(c: Color32) -> Color32 {
    let l = 0.299 * f32::from(c.r()) + 0.587 * f32::from(c.g()) + 0.114 * f32::from(c.b());
    if l > 150.0 {
        Color32::from_rgb(0x15, 0x18, 0x20)
    } else {
        Color32::WHITE
    }
}

/// What a dragged card carries.
struct TaskDrag {
    iid: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prio {
    Urgent,
    Important,
    Medium,
    Low,
}

/// Planner's ranks of priority, from the number a task keeps.
fn prio(p: u8) -> Prio {
    match p {
        1 => Prio::Urgent,
        2..=4 => Prio::Important,
        8..=10 => Prio::Low,
        _ => Prio::Medium,
    }
}

fn prio_label(p: Prio) -> &'static str {
    match p {
        Prio::Urgent => t!("tasks.priority_urgent"),
        Prio::Important => t!("tasks.priority_important"),
        Prio::Medium => t!("tasks.priority_medium"),
        Prio::Low => t!("tasks.priority_low"),
    }
}

const PRIOS: [(Prio, u8); 4] = [
    (Prio::Urgent, 1),
    (Prio::Important, 3),
    (Prio::Medium, 0),
    (Prio::Low, 9),
];

const PROGRESS: [u8; 3] = [0, 50, 100];

fn progress_label(p: u8) -> &'static str {
    match p {
        0 => t!("tasks.progress_0"),
        100 => t!("tasks.progress_100"),
        _ => t!("tasks.progress_50"),
    }
}

/// Where a progress falls: not started, under way, done.
fn progress_step(p: u8) -> u8 {
    match p {
        0 => 0,
        100.. => 100,
        _ => 50,
    }
}

/// A date as a card shows it: day and month in the language's order, and
/// the year when it is another.
fn short_date(d: NaiveDate) -> String {
    let this_year = d.year() == Local::now().year();
    match (crate::lang::current(), this_year) {
        (crate::lang::Lang::En, true) => d.format("%m/%d").to_string(),
        (crate::lang::Lang::En, false) => d.format("%m/%d/%y").to_string(),
        (_, true) => d.format("%d/%m").to_string(),
        (_, false) => d.format("%d/%m/%y").to_string(),
    }
}

fn long_date(d: NaiveDate) -> String {
    match crate::lang::current() {
        crate::lang::Lang::En => d.format("%m/%d/%Y").to_string(),
        crate::lang::Lang::Pt => d.format("%d/%m/%Y").to_string(),
    }
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

/// The due date's group: late, today, tomorrow, this week, next week (from
/// Sunday), later, or none.
fn due_group(d: &str, today: NaiveDate) -> usize {
    let Some(day) = date_of(d) else {
        return 6;
    };
    let start = today - chrono::Days::new(u64::from(today.weekday().num_days_from_sunday()));
    if day < today {
        0
    } else if day == today {
        1
    } else if Some(day) == today.succ_opt() {
        2
    } else if day <= start + chrono::Days::new(6) {
        3
    } else if day <= start + chrono::Days::new(13) {
        4
    } else {
        5
    }
}

fn due_title(i: usize) -> &'static str {
    match i {
        0 => t!("tasks.due_late"),
        1 => t!("tasks.due_today"),
        2 => t!("tasks.due_tomorrow"),
        3 => t!("tasks.due_week"),
        4 => t!("tasks.due_next_week"),
        5 => t!("tasks.due_later"),
        _ => t!("tasks.due_none"),
    }
}

/// One column on screen: a column of the board, or a group of tasks.
struct Col<'a> {
    key: String,
    title: String,
    /// The board's column it is (grouped by column).
    bucket: Option<&'a TaskItem>,
    /// A dot by its name (a priority, a progress).
    dot: Option<Color32>,
    open: Vec<&'a TaskItem>,
    /// The done ones, shown on request (not when grouped by progress).
    done: Vec<&'a TaskItem>,
}

fn columns<'a>(core: &Core, b: &'a Board, st: &BoardUi) -> Vec<Col<'a>> {
    let me = core.me_id();
    let mine = |t: &TaskItem| !st.mine || b.shown(&t.id).is_some_and(|x| x.a.contains(&me));
    let finished = |t: &&TaskItem| b.shown(&t.id).is_some_and(ItemBody::done);
    let split = |list: Vec<&'a TaskItem>| -> (Vec<&'a TaskItem>, Vec<&'a TaskItem>) {
        let (done, open) = list.into_iter().partition(|t| finished(t));
        (open, done)
    };
    if st.group == Group::Bucket {
        return b
            .buckets()
            .into_iter()
            .map(|c| {
                let tasks = b.tasks_in(&c.id).into_iter().filter(|t| mine(t)).collect();
                let (open, done) = split(tasks);
                Col {
                    key: c.id.clone(),
                    title: b
                        .shown(&c.id)
                        .map_or_else(|| t!("tasks.locked_column").to_owned(), |x| x.t.clone()),
                    bucket: Some(c),
                    dot: None,
                    open,
                    done,
                }
            })
            .collect();
    }
    let all: Vec<&TaskItem> = b
        .tasks()
        .into_iter()
        .filter(|t| b.shown(&t.id).is_some() && mine(t))
        .collect();
    let body = |t: &TaskItem| b.shown(&t.id).cloned().unwrap_or_default();
    let mut cols = Vec::new();
    match st.group {
        Group::Bucket => {}
        Group::Progress => {
            for (i, p) in PROGRESS.into_iter().enumerate() {
                cols.push(Col {
                    key: format!("progresso-{p}"),
                    title: progress_label(p).to_owned(),
                    bucket: None,
                    dot: Some([FAINT(), ACCENT_SOFT(), ACCENT()][i]),
                    open: all
                        .iter()
                        .copied()
                        .filter(|t| progress_step(body(t).p) == p)
                        .collect(),
                    done: Vec::new(),
                });
            }
        }
        Group::Priority => {
            for (p, _) in PRIOS {
                let list = all
                    .iter()
                    .copied()
                    .filter(|t| prio(body(t).pr) == p)
                    .collect();
                let (open, done) = split(list);
                cols.push(Col {
                    key: format!("prioridade-{}", prio_label(p)),
                    title: prio_label(p).to_owned(),
                    bucket: None,
                    dot: Some(match p {
                        Prio::Urgent => DANGER,
                        Prio::Important => WARN,
                        Prio::Medium => ONLINE,
                        Prio::Low => FAINT(),
                    }),
                    open,
                    done,
                });
            }
        }
        Group::Due => {
            let today = today();
            for i in 0..7 {
                let list: Vec<&TaskItem> = all
                    .iter()
                    .copied()
                    .filter(|t| due_group(&body(t).d, today) == i)
                    .collect();
                if list.is_empty() {
                    continue;
                }
                let (open, done) = split(list);
                cols.push(Col {
                    key: format!("prazo-{i}"),
                    title: due_title(i).to_owned(),
                    bucket: None,
                    dot: (i == 0).then_some(DANGER),
                    open,
                    done,
                });
            }
        }
        Group::Assignee => {
            let mut people: Vec<i64> = Vec::new();
            for t in &all {
                for u in body(t).a {
                    if !people.contains(&u) {
                        people.push(u);
                    }
                }
            }
            let server = core.servers.iter().find(|s| s.channel(b.cid).is_some());
            let name = |u: i64| {
                let user = core.user(u);
                server.map_or_else(|| user.name().to_owned(), |s| s.name_of(&user).to_owned())
            };
            people.sort_by_key(|u| name(*u).to_lowercase());
            let nobody: Vec<&TaskItem> = all
                .iter()
                .copied()
                .filter(|t| body(t).a.is_empty())
                .collect();
            if !nobody.is_empty() {
                let (open, done) = split(nobody);
                cols.push(Col {
                    key: "ninguem".into(),
                    title: t!("tasks.unassigned").into(),
                    bucket: None,
                    dot: None,
                    open,
                    done,
                });
            }
            for u in people {
                let list = all
                    .iter()
                    .copied()
                    .filter(|t| body(t).a.contains(&u))
                    .collect();
                let (open, done) = split(list);
                cols.push(Col {
                    key: format!("pessoa-{u}"),
                    title: name(u),
                    bucket: None,
                    dot: None,
                    open,
                    done,
                });
            }
        }
    }
    cols
}

// ---------------------------------------------------------------- the board

pub fn draw(ui: &mut Ui, core: &mut Core, acts: &mut Acts) {
    let Some((_, c)) = core.current_channel() else {
        return;
    };
    let (cid, name) = (c.id, c.label().to_owned());
    let mut st = core
        .boards
        .get_mut(&cid)
        .map(|b| std::mem::take(&mut b.ui))
        .unwrap_or_default();
    {
        let core: &Core = core;
        head(ui, core, cid, &name, &mut st, acts);
        egui::CentralPanel::default()
            .frame(Frame::new().inner_margin(Margin {
                left: 16,
                right: 16,
                top: 12,
                bottom: 12,
            }))
            .show(ui, |ui| body(ui, core, cid, &mut st, acts));
    }
    if let Some(b) = core.boards.get_mut(&cid) {
        b.ui = st;
    }
}

/// A switch that reads as a pill: lit while on.
fn pill_toggle(ui: &mut Ui, text: &str, on: bool) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::bold(13.0), TEXT());
    let size = vec2(galley.size().x + 24.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    crate::smoke::target(|| format!("botao:{text}"), rect);
    let fill = match (on, resp.hovered()) {
        (true, _) => ACCENT_SOFT(),
        (false, true) => BG3(),
        (false, false) => Color32::TRANSPARENT,
    };
    ui.painter().rect_filled(rect, CornerRadius::same(15), fill);
    if !on {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(15),
            Stroke::new(1.0, BG4()),
            StrokeKind::Inside,
        );
    }
    let ink = if on { ACCENT() } else { MUTED() };
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn head(ui: &mut Ui, core: &Core, cid: i64, name: &str, st: &mut BoardUi, acts: &mut Acts) {
    let show_members = core.show_members;
    super::header(ui, "tasks-head", |ui| {
        ui.add(Icon::Tasks.tinted(MUTED()));
        ui.label(
            egui::RichText::new(name)
                .font(theme::bold(15.0))
                .color(TEXT()),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let style = if show_members { Ib::Normal } else { Ib::Bare };
            if widgets::icon_button(ui, Icon::Users, 34.0, style, t!("chat.members_list")).clicked()
            {
                acts.later(|c| c.show_members = !c.show_members);
            }
            if pill_toggle(ui, t!("tasks.mine"), st.mine).clicked() {
                st.mine = !st.mine;
            }
            let mut g = st.group;
            ComboBox::from_id_salt(("agrupar", cid))
                .width(170.0)
                .selected_text(tf!("tasks.group_label", group = g.label()))
                .show_ui(ui, |ui| {
                    for x in Group::ALL {
                        ui.selectable_value(&mut g, x, x.label());
                    }
                });
            st.group = g;
        });
    });
}

fn body(ui: &mut Ui, core: &Core, cid: i64, st: &mut BoardUi, acts: &mut Acts) {
    let Some(b) = core.boards.get(&cid) else {
        super::empty(ui, t!("tasks.loading"), "");
        return;
    };
    if !b.loaded {
        match &b.error {
            Some(e) => failed(ui, cid, e, acts),
            None => super::empty(ui, t!("tasks.loading"), ""),
        }
        return;
    }
    match &b.kid {
        None if b.edit => return super::empty(ui, t!("tasks.loading"), ""),
        None => {
            return super::empty(
                ui,
                t!("tasks.not_started_title"),
                t!("tasks.not_started_text"),
            );
        }
        Some(_) if !b.readable(&core.e2e) => {
            return super::empty(
                ui,
                t!("tasks.waiting_key_title"),
                t!("tasks.waiting_key_text"),
            );
        }
        _ => {}
    }
    if !b.edit {
        ui.label(
            egui::RichText::new(t!("tasks.read_only"))
                .font(theme::small())
                .color(MUTED()),
        );
        ui.add_space(8.0);
    }
    let cols = columns(core, b, st);
    let names = b.label_names();
    // The columns end above the board's scroll bar.
    let height = (ui.available_height() - 16.0).max(200.0);
    let mut dropped: Option<(String, String, Option<String>)> = None;
    ScrollArea::horizontal()
        .id_salt(("quadro", cid))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                for col in &cols {
                    if let Some(d) = column(ui, core, b, st, col, &names, height, acts) {
                        dropped = Some(d);
                    }
                }
                if st.group == Group::Bucket && b.edit {
                    add_column(ui, cid, st, acts);
                }
                if cols.is_empty() && st.group != Group::Bucket {
                    ui.label(egui::RichText::new(t!("tasks.none")).color(FAINT()));
                }
            });
        });
    if let Some((iid, parent, before)) = dropped {
        acts.later(move |c| c.place_item(cid, &iid, &parent, before.as_deref()));
    }
}

fn failed(ui: &mut Ui, cid: i64, error: &str, acts: &mut Acts) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() / 2.0 - 50.0).max(0.0));
        ui.label(
            egui::RichText::new(t!("tasks.load_failed"))
                .font(theme::bold(17.0))
                .color(TEXT()),
        );
        ui.add_space(6.0);
        ui.label(egui::RichText::new(error).color(MUTED()));
        ui.add_space(12.0);
        if Button::ghost(t!("tasks.retry")).show(ui).clicked() {
            acts.later(move |c| c.load_board(cid));
        }
    });
}

/// One column with its cards. Returns a card dropped on it: which, into
/// which column, before which card.
#[allow(clippy::too_many_arguments)]
fn column(
    ui: &mut Ui,
    core: &Core,
    b: &Board,
    st: &mut BoardUi,
    col: &Col<'_>,
    names: &[String],
    height: f32,
    acts: &mut Acts,
) -> Option<(String, String, Option<String>)> {
    let editable = b.edit && col.bucket.is_some();
    let cid = b.cid;
    let r = ui.allocate_ui_with_layout(vec2(COL_W, height), Layout::top_down(Align::Min), |ui| {
        Frame::new()
            .fill(BG1())
            .corner_radius(CornerRadius::same(RADIUS))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(COL_W - 16.0);
                ui.set_min_height(height - 16.0);
                col_head(ui, b, st, col, editable, acts);
                if editable && let Some(bucket) = col.bucket {
                    add_task(ui, cid, &bucket.id, st, acts);
                }
                ui.add_space(6.0);
                let mut slots: Vec<(String, Rect)> = Vec::new();
                ScrollArea::vertical()
                    .id_salt(("coluna", cid, &col.key))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for t in &col.open {
                            let r = card(ui, core, b, t, names, editable, acts);
                            slots.push((t.id.clone(), r));
                        }
                        if !col.done.is_empty() {
                            let open = st.show_done.contains(&col.key);
                            let label = tf!("tasks.done_count", n = col.done.len());
                            let (rect, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 26.0),
                                Sense::click(),
                            );
                            crate::smoke::target(|| format!("concluidas:{}", col.title), rect);
                            let ink = if resp.hovered() { TEXT() } else { MUTED() };
                            (if open { Icon::Down } else { Icon::Right })
                                .image(icons::SMALL, ink)
                                .paint_at(
                                    ui,
                                    Rect::from_center_size(
                                        pos2(rect.left() + 9.0, rect.center().y),
                                        Vec2::splat(icons::SMALL),
                                    ),
                                );
                            ui.painter().text(
                                pos2(rect.left() + 22.0, rect.center().y),
                                Align2::LEFT_CENTER,
                                label,
                                theme::bold(13.0),
                                ink,
                            );
                            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                if open {
                                    st.show_done.remove(&col.key);
                                } else {
                                    st.show_done.insert(col.key.clone());
                                }
                            }
                            if open {
                                for t in &col.done {
                                    card(ui, core, b, t, names, editable, acts);
                                }
                            }
                        }
                        if col.open.is_empty() && col.done.is_empty() {
                            ui.label(
                                egui::RichText::new(t!("tasks.empty_column"))
                                    .font(theme::small())
                                    .color(FAINT()),
                            );
                        }
                    });
                slots
            })
            .inner
    });
    let rect = r.response.rect;
    let slots = r.inner;
    let bucket = col.bucket.filter(|_| editable)?;
    let zone = ui.interact(rect, Id::unique(("soltar", cid, &col.key)), Sense::hover());
    let held = zone.dnd_hover_payload::<TaskDrag>();
    let released = zone.dnd_release_payload::<TaskDrag>();
    let drag = released.as_ref().or(held.as_ref())?;
    let y = ui.ctx().pointer_hover_pos().map_or(f32::MAX, |p| p.y);
    let before = slots
        .iter()
        .find(|(id, r)| *id != drag.iid && r.center().y > y)
        .map(|(id, r)| (id.clone(), r.top()));
    let line = match &before {
        Some((_, top)) => top - 4.0,
        None => slots
            .iter()
            .filter(|(id, _)| *id != drag.iid)
            .map(|(_, r)| r.bottom() + 4.0)
            .fold(rect.top() + 80.0, f32::max),
    };
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS),
        Stroke::new(1.5, ACCENT()),
        StrokeKind::Inside,
    );
    ui.painter().hline(
        (rect.left() + 12.0)..=(rect.right() - 12.0),
        line,
        Stroke::new(2.0, ACCENT()),
    );
    released.map(|d| (d.iid.clone(), bucket.id.clone(), before.map(|(id, _)| id)))
}

fn col_head(
    ui: &mut Ui,
    b: &Board,
    st: &mut BoardUi,
    col: &Col<'_>,
    editable: bool,
    acts: &mut Acts,
) {
    let cid = b.cid;
    let renaming = col
        .bucket
        .is_some_and(|c| st.renaming.as_ref().is_some_and(|(id, _)| *id == c.id));
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 30.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            if renaming && let (Some(c), Some((_, text))) = (col.bucket, st.renaming.as_mut()) {
                let r = widgets::input(ui, text, sealed::TITLE_MAX, false, t!("tasks.column_name"));
                if std::mem::take(&mut st.focus) {
                    r.request_focus();
                }
                if r.lost_focus() {
                    let keep = !ui.input(|i| i.key_pressed(Key::Escape));
                    if let Some((_, name)) = st.renaming.take()
                        && keep
                    {
                        let iid = c.id.clone();
                        acts.later(move |core| core.rename_bucket(cid, &iid, &name));
                    }
                }
                return;
            }
            if let Some(dot) = col.dot {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 4.5, dot);
            }
            let count = col.open.len() + col.done.len();
            let right = if editable { 34.0 } else { 0.0 } + 30.0;
            ui.allocate_ui(vec2((ui.available_width() - right).max(20.0), 24.0), |ui| {
                widgets::ellipsis(ui, &col.title, theme::bold(14.0), TEXT());
            });
            ui.label(
                egui::RichText::new(count.to_string())
                    .font(theme::small())
                    .color(FAINT()),
            );
            if editable && let Some(c) = col.bucket {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let r = widgets::icon_button(
                        ui,
                        Icon::More,
                        28.0,
                        Ib::Bare,
                        t!("tasks.column_menu"),
                    );
                    crate::smoke::target(|| format!("menu-coluna:{}", col.title), r.rect);
                    if r.clicked()
                        && let Some(iid) = sealed::id_bytes(&c.id)
                    {
                        let anchor = r.rect;
                        acts.later(move |core| {
                            core.pop = Some(Pop {
                                kind: PopKind::Bucket { cid, iid },
                                anchor,
                            })
                        });
                    }
                });
            }
        },
    );
}

/// "Adicionar tarefa" at the top of a column, and the title being written.
fn add_task(ui: &mut Ui, cid: i64, bucket: &str, st: &mut BoardUi, acts: &mut Acts) {
    let here = st.adding.as_ref().is_some_and(|(b, _)| b == bucket);
    if !here {
        let r = Button::ghost(t!("tasks.add_task")).small().wide().show(ui);
        if r.clicked() {
            st.adding = Some((bucket.to_owned(), String::new()));
            st.renaming = None;
            st.new_bucket = None;
            st.focus = true;
        }
        return;
    }
    let Some((_, title)) = st.adding.as_mut() else {
        return;
    };
    let r = widgets::input(ui, title, sealed::TITLE_MAX, false, t!("tasks.task_name"));
    crate::smoke::target(|| "nova-tarefa".to_owned(), r.rect);
    if std::mem::take(&mut st.focus) {
        r.request_focus();
    }
    if r.lost_focus() {
        let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
        let typed = st
            .adding
            .as_ref()
            .map(|(_, t)| t.trim().to_owned())
            .unwrap_or_default();
        if enter && !typed.is_empty() {
            let bucket = bucket.to_owned();
            acts.later(move |c| c.new_task(cid, &bucket, &typed));
            // Ready for the next one, as Planner keeps it open.
            if let Some((_, t)) = st.adding.as_mut() {
                t.clear();
            }
            st.focus = true;
        } else if escape || typed.is_empty() || !enter {
            st.adding = None;
        }
    }
}

/// "Adicionar nova coluna", after the last one.
fn add_column(ui: &mut Ui, cid: i64, st: &mut BoardUi, acts: &mut Acts) {
    ui.allocate_ui_with_layout(vec2(COL_W, 44.0), Layout::top_down(Align::Min), |ui| {
        let Some(name) = st.new_bucket.as_mut() else {
            if Button::ghost(t!("tasks.add_column"))
                .wide()
                .show(ui)
                .clicked()
            {
                st.new_bucket = Some(String::new());
                st.adding = None;
                st.renaming = None;
                st.focus = true;
            }
            return;
        };
        let r = widgets::input(ui, name, sealed::TITLE_MAX, false, t!("tasks.column_name"));
        crate::smoke::target(|| "nova-coluna".to_owned(), r.rect);
        if std::mem::take(&mut st.focus) {
            r.request_focus();
        }
        if r.lost_focus() {
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            let typed = name.trim().to_owned();
            if enter && !typed.is_empty() {
                acts.later(move |c| c.new_bucket(cid, &typed));
            }
            st.new_bucket = None;
        }
    });
}

// ---------------------------------------------------------------- a card

/// The circle that says how far a task is: empty, half full, ticked.
fn paint_progress(ui: &Ui, center: egui::Pos2, r: f32, p: u8, hovered: bool) {
    let painter = ui.painter();
    match progress_step(p) {
        100 => {
            painter.circle_filled(center, r, ACCENT());
            Icon::Check
                .image(r * 1.5, ACCENT_INK())
                .paint_at(ui, Rect::from_center_size(center, Vec2::splat(r * 1.5)));
        }
        50 => {
            painter.circle_stroke(center, r, Stroke::new(1.5, ACCENT()));
            let points: Vec<egui::Pos2> = (0..=16)
                .map(|i| {
                    let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 16.0;
                    center + (r - 1.0) * vec2(a.cos(), -a.sin())
                })
                .collect();
            painter.add(Shape::convex_polygon(points, ACCENT(), Stroke::NONE));
        }
        _ => {
            painter.circle_stroke(
                center,
                r,
                Stroke::new(1.5, if hovered { TEXT() } else { MUTED() }),
            );
            if hovered {
                Icon::Check
                    .image(r * 1.4, MUTED())
                    .paint_at(ui, Rect::from_center_size(center, Vec2::splat(r * 1.4)));
            }
        }
    }
}

/// What the row under a card's title says.
enum Meta {
    Due(String, bool),
    Checks(usize, usize),
    Notes,
    Prio(Prio),
}

fn metas(body: &ItemBody) -> Vec<Meta> {
    let mut out = Vec::new();
    if let Some(d) = date_of(&body.d) {
        out.push(Meta::Due(short_date(d), d < today() && !body.done()));
    }
    if !body.c.is_empty() {
        out.push(Meta::Checks(
            body.c.iter().filter(|c| c.k).count(),
            body.c.len(),
        ));
    }
    if !body.n.trim().is_empty() {
        out.push(Meta::Notes);
    }
    let p = prio(body.pr);
    if p != Prio::Medium {
        out.push(Meta::Prio(p));
    }
    out
}

/// A task's card. Returns where it was drawn.
fn card(
    ui: &mut Ui,
    core: &Core,
    b: &Board,
    t: &TaskItem,
    names: &[String],
    editable: bool,
    acts: &mut Acts,
) -> Rect {
    let cid = b.cid;
    let w = ui.available_width();
    let Some(body) = b.shown(&t.id) else {
        return locked_card(ui, t, w);
    };
    let done = body.done();
    let inner = w - 2.0 * PAD;
    // The title, struck through once done.
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &body.t,
        0.0,
        egui::TextFormat {
            font_id: theme::body(),
            color: if done { MUTED() } else { TEXT() },
            strikethrough: if done {
                Stroke::new(1.0, MUTED())
            } else {
                Stroke::NONE
            },
            ..Default::default()
        },
    );
    job.wrap.max_width = inner - 26.0;
    let title = ui.painter().layout_job(job);
    // The labels, as many rows as they take.
    let chips: Vec<(Arc<Galley>, Color32)> = body
        .l
        .iter()
        .map(|&i| {
            let c = label_color(i);
            let g = ui
                .painter()
                .layout_no_wrap(label_name(names, i), theme::bold(11.0), ink_on(c));
            (g, c)
        })
        .collect();
    let mut chip_rows = 0;
    let mut x = 0.0;
    for (g, _) in &chips {
        let cw = g.size().x.min(inner) + 14.0;
        if chip_rows == 0 || x + cw > inner {
            chip_rows += 1;
            x = 0.0;
        }
        x += cw + 4.0;
    }
    let chips_h = if chip_rows > 0 {
        chip_rows as f32 * 22.0 + 4.0
    } else {
        0.0
    };
    let meta = metas(body);
    let people: Vec<User> = body.a.iter().map(|u| core.user(*u)).collect();
    let foot = !meta.is_empty() || !people.is_empty();
    let h = PAD + chips_h + title.size().y.max(20.0) + if foot { 30.0 } else { 0.0 } + PAD;
    let sense = if editable {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), sense);
    crate::smoke::target(|| format!("tarefa:{}", body.t), rect);
    if editable {
        resp.dnd_set_drag_payload(TaskDrag { iid: t.id.clone() });
    }
    let held = resp.dragged();
    let circle = Rect::from_center_size(
        pos2(rect.left() + PAD + 10.0, rect.top() + PAD + chips_h + 10.0),
        Vec2::splat(20.0),
    );
    let tick = ui
        .interact(circle, Id::unique(("concluir", cid, &t.id)), Sense::click())
        .on_hover_text(if done {
            t!("tasks.mark_undone")
        } else {
            t!("tasks.mark_done")
        });
    if ui.is_rect_visible(rect) {
        let fill = if resp.hovered() || held { BG4() } else { BG3() };
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_MD),
            if held {
                fill.gamma_multiply(0.45)
            } else {
                fill
            },
        );
        // An edit still on its way: a faint edge until the server has it.
        if b.local.contains_key(&t.id) || t.rev == 0 {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(RADIUS_MD),
                Stroke::new(1.0, ACCENT_SOFT()),
                StrokeKind::Inside,
            );
        }
        let mut x = rect.left() + PAD;
        let mut y = rect.top() + PAD;
        for (g, c) in &chips {
            let cw = g.size().x.min(inner) + 14.0;
            if x + cw > rect.right() - PAD + 0.5 && x > rect.left() + PAD {
                x = rect.left() + PAD;
                y += 22.0;
            }
            let r = Rect::from_min_size(pos2(x, y), vec2(cw.min(inner), 18.0));
            ui.painter().rect_filled(r, CornerRadius::same(9), *c);
            let text_at = pos2(r.left() + 7.0, r.center().y - g.size().y / 2.0);
            ui.painter()
                .with_clip_rect(r.shrink2(vec2(6.0, 0.0)))
                .galley(text_at, g.clone(), ink_on(*c));
            x += cw + 4.0;
        }
        paint_progress(ui, circle.center(), 8.0, body.p, tick.hovered() && b.edit);
        // One line sits level with the circle; more start at its top.
        let ty = rect.top() + PAD + chips_h + ((20.0 - title.size().y) / 2.0).max(0.0);
        ui.painter()
            .galley(pos2(rect.left() + PAD + 26.0, ty), title.clone(), TEXT());
        if foot {
            let row = rect.bottom() - PAD - 12.0;
            let mut x = rect.left() + PAD;
            for m in &meta {
                x += paint_meta(ui, m, pos2(x, row)) + 10.0;
            }
            // The people, overlapping, at the right.
            let shown = people.len().min(3);
            let mut ax = rect.right() - PAD - 22.0;
            if people.len() > 3 {
                let more = format!("+{}", people.len() - 3);
                let g = ui
                    .painter()
                    .layout_no_wrap(more, theme::bold(11.0), MUTED());
                ui.painter().galley(
                    pos2(ax + 22.0 - g.size().x, row - g.size().y / 2.0),
                    g.clone(),
                    MUTED(),
                );
                ax -= g.size().x + 4.0;
            }
            for u in people.iter().take(shown) {
                let r = Rect::from_center_size(pos2(ax + 11.0, row), Vec2::splat(22.0));
                ui.painter().circle_filled(r.center(), 12.5, BG3());
                widgets::paint_avatar(ui, core, u, r, false, BG3());
                ax -= 16.0;
            }
        }
    }
    let iid = t.id.clone();
    if tick.clicked() {
        if b.edit {
            acts.later(move |c| c.toggle_done(cid, &iid));
        }
    } else if resp.clicked() {
        acts.later(move |c| c.open_task(cid, &iid));
    }
    if resp.secondary_clicked()
        && let Some(id) = sealed::id_bytes(&t.id)
    {
        let at = resp.interact_pointer_pos().unwrap_or(rect.center());
        acts.later(move |c| {
            c.pop = Some(Pop {
                kind: PopKind::TaskCard { cid, iid: id },
                anchor: Rect::from_min_size(at, Vec2::ZERO),
            })
        });
    }
    // Held: the card goes along with the pointer.
    if held && let Some(p) = ui.ctx().pointer_interact_pos() {
        let painter = ui
            .ctx()
            .layer_painter(LayerId::new(Order::Tooltip, Id::unique(("arrasto", &t.id))));
        let ghost = Rect::from_min_size(p - vec2(w / 2.0, 18.0), vec2(w, 36.0));
        painter.rect_filled(
            ghost.translate(vec2(0.0, 6.0)),
            CornerRadius::same(RADIUS_MD),
            Color32::from_black_alpha(0x60),
        );
        painter.rect_filled(ghost, CornerRadius::same(RADIUS_MD), BG4());
        let mut job =
            egui::text::LayoutJob::simple_singleline(body.t.clone(), theme::body(), TEXT());
        job.wrap = egui::text::TextWrapping::truncate_at_width(w - 2.0 * PAD);
        let g = painter.layout_job(job);
        painter.galley(
            pos2(ghost.left() + PAD, ghost.center().y - g.size().y / 2.0),
            g,
            TEXT(),
        );
    }
    rect
}

/// One thing in the row under a title; returns how wide it was.
fn paint_meta(ui: &Ui, m: &Meta, at: egui::Pos2) -> f32 {
    let small = icons::SMALL;
    let icon_and_text = |icon: Icon, text: &str, ink: Color32, fill: Option<Color32>| -> f32 {
        let g = ui
            .painter()
            .layout_no_wrap(text.to_owned(), theme::bold(12.0), ink);
        let w = small + 4.0 + g.size().x;
        if let Some(fill) = fill {
            let r = Rect::from_min_max(
                pos2(at.x - 4.0, at.y - 10.0),
                pos2(at.x + w + 4.0, at.y + 10.0),
            );
            ui.painter().rect_filled(r, CornerRadius::same(5), fill);
        }
        icon.image(small, ink).paint_at(
            ui,
            Rect::from_center_size(pos2(at.x + small / 2.0, at.y), Vec2::splat(small)),
        );
        ui.painter()
            .galley(pos2(at.x + small + 4.0, at.y - g.size().y / 2.0), g, ink);
        w + if fill.is_some() { 4.0 } else { 0.0 }
    };
    match m {
        Meta::Due(text, late) => {
            if *late {
                icon_and_text(Icon::Calendar, text, Color32::WHITE, Some(DANGER))
            } else {
                icon_and_text(Icon::Calendar, text, MUTED(), None)
            }
        }
        Meta::Checks(done, all) => {
            let ink = if done == all { ONLINE } else { MUTED() };
            icon_and_text(Icon::ListChecks, &format!("{done}/{all}"), ink, None)
        }
        Meta::Notes => {
            Icon::Text.image(small, MUTED()).paint_at(
                ui,
                Rect::from_center_size(pos2(at.x + small / 2.0, at.y), Vec2::splat(small)),
            );
            small
        }
        Meta::Prio(p) => {
            let side = 16.0;
            let c = pos2(at.x + side / 2.0, at.y);
            match p {
                Prio::Urgent => {
                    ui.painter().circle_filled(c, side / 2.0, DANGER);
                    ui.painter().text(
                        c,
                        Align2::CENTER_CENTER,
                        "!",
                        theme::bold(12.0),
                        Color32::WHITE,
                    );
                }
                Prio::Important => {
                    ui.painter()
                        .text(c, Align2::CENTER_CENTER, "!", theme::bold(15.0), WARN);
                }
                _ => {
                    Icon::Down
                        .image(small, ACCENT())
                        .paint_at(ui, Rect::from_center_size(c, Vec2::splat(small)));
                }
            }
            side
        }
    }
}

/// A task this PC does not open (yet): it says so, nothing more.
fn locked_card(ui: &mut Ui, t: &TaskItem, w: f32) -> Rect {
    let text = match &t.seal {
        ItemSeal::Refused(why) => tf!("tasks.refused", why = why),
        _ => t!("tasks.locked").to_owned(),
    };
    let g = ui
        .painter()
        .layout(text, theme::small(), FAINT(), w - 2.0 * PAD);
    let (rect, _) = ui.allocate_exact_size(vec2(w, g.size().y + 2.0 * PAD), Sense::hover());
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_MD),
        Stroke::new(1.0, BG4()),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(pos2(rect.left() + PAD, rect.top() + PAD), g, FAINT());
    rect
}

// ---------------------------------------------------------------- menus

/// The rows of a column's menu, for its size.
pub(super) fn bucket_menu_rows(core: &Core, cid: i64, iid: &[u8; 16]) -> usize {
    let id = sealed::id_text(iid);
    let Some(b) = core.boards.get(&cid) else {
        return 1;
    };
    let cols = b.buckets();
    let at = cols.iter().position(|c| c.id == id);
    let mut n = 2;
    if at.is_some_and(|i| i > 0) {
        n += 1;
    }
    if at.is_some_and(|i| i + 1 < cols.len()) {
        n += 1;
    }
    n
}

/// A column's menu: rename, move, delete.
pub(super) fn bucket_menu(ui: &mut Ui, core: &Core, cid: i64, iid: &[u8; 16], acts: &mut Acts) {
    let id = sealed::id_text(iid);
    let Some(b) = core.boards.get(&cid) else {
        acts.later(|c| c.pop = None);
        return;
    };
    let cols = b.buckets();
    let Some(at) = cols.iter().position(|c| c.id == id) else {
        acts.later(|c| c.pop = None);
        return;
    };
    let name = b.shown(&id).map(|x| x.t.clone()).unwrap_or_default();
    if super::modals::menu_item(ui, t!("tasks.rename"), false) {
        let (id, name) = (id.clone(), name.clone());
        acts.later(move |c| {
            c.pop = None;
            if let Some(b) = c.boards.get_mut(&cid) {
                b.ui.renaming = Some((id, name));
                b.ui.adding = None;
                b.ui.focus = true;
            }
        });
    }
    if at > 0 {
        let before = cols[at - 1].id.clone();
        if super::modals::menu_item(ui, t!("tasks.move_left"), false) {
            let id = id.clone();
            acts.later(move |c| {
                c.pop = None;
                c.place_item(cid, &id, "", Some(&before));
            });
        }
    }
    if at + 1 < cols.len() {
        let before = cols.get(at + 2).map(|c| c.id.clone());
        if super::modals::menu_item(ui, t!("tasks.move_right"), false) {
            let id = id.clone();
            acts.later(move |c| {
                c.pop = None;
                c.place_item(cid, &id, "", before.as_deref());
            });
        }
    }
    if super::modals::menu_item(ui, t!("tasks.delete_column"), true) {
        let n = b.tasks_in(&id).len();
        let text = tf!("tasks.delete_column_body", name = name, n = n);
        let iid = *iid;
        acts.later(move |c| {
            c.pop = None;
            c.confirm(
                t!("tasks.delete_column"),
                &text,
                t!("tasks.delete_column"),
                Action::DeleteTaskItem { cid, iid },
            );
        });
    }
}

pub(super) fn card_menu_rows(core: &Core, cid: i64) -> usize {
    if core.boards.get(&cid).is_some_and(|b| b.edit) {
        3
    } else {
        1
    }
}

/// A card's menu (a right click on it): open it, finish it, delete it.
pub(super) fn card_menu(ui: &mut Ui, core: &Core, cid: i64, iid: &[u8; 16], acts: &mut Acts) {
    let id = sealed::id_text(iid);
    let Some((b, body)) = core
        .boards
        .get(&cid)
        .and_then(|b| b.shown(&id).map(|x| (b, x.clone())))
    else {
        acts.later(|c| c.pop = None);
        return;
    };
    if super::modals::menu_item(ui, t!("tasks.open"), false) {
        let id = id.clone();
        acts.later(move |c| {
            c.pop = None;
            c.open_task(cid, &id);
        });
    }
    if !b.edit {
        return;
    }
    let label = if body.done() {
        t!("tasks.mark_undone")
    } else {
        t!("tasks.mark_done")
    };
    if super::modals::menu_item(ui, label, false) {
        let id = id.clone();
        acts.later(move |c| {
            c.pop = None;
            c.toggle_done(cid, &id);
        });
    }
    if super::modals::menu_item(ui, t!("tasks.delete_task"), true) {
        let text = tf!("tasks.delete_task_body", name = body.t);
        let iid = *iid;
        acts.later(move |c| {
            c.pop = None;
            c.confirm(
                t!("tasks.delete_task"),
                &text,
                t!("tasks.delete_task"),
                Action::DeleteTaskItem { cid, iid },
            );
        });
    }
}

// ---------------------------------------------------------------- a task's window

/// The window of a task: its title, people, labels, column, progress,
/// priority, dates, notes and checklist. Edited here, it saves itself
/// (core/tasks.rs `tick_task_dialog`).
pub(super) fn task_dialog(
    ui: &mut Ui,
    core: &Core,
    d: &mut TaskDialog,
    focus: bool,
    acts: &mut Acts,
) {
    let cid = d.cid;
    let Some(b) = core.boards.get(&cid) else {
        acts.later(Core::close_modal);
        return;
    };
    let Some(item) = b.items.get(&d.iid).cloned() else {
        acts.later(Core::close_modal);
        return;
    };
    let edit = b.edit;
    let names = b.label_names();
    let server = core.servers.iter().find(|s| s.channel(cid).is_some());
    let column = b
        .shown(&item.parent)
        .map(|x| x.t.clone())
        .unwrap_or_default();
    widgets::sub(ui, &tf!("tasks.in_column", column = column));
    ui.add_space(4.0);
    let r = ui.add(
        TextEdit::singleline(&mut d.draft.t)
            .font(theme::h3())
            .char_limit(sealed::TITLE_MAX)
            .desired_width(f32::INFINITY)
            .interactive(edit)
            .hint_text(egui::RichText::new(t!("tasks.task_name")).color(FAINT()))
            .margin(Margin::symmetric(10, 8))
            .background_color(BG1()),
    );
    crate::smoke::target(|| "titulo-tarefa".to_owned(), r.rect);
    if focus && d.draft.t.is_empty() {
        r.request_focus();
    }
    if r.changed() {
        d.edited = Some(Instant::now());
    }
    ui.add_space(12.0);
    people(ui, core, b, server, d, edit);
    ui.add_space(10.0);
    labels(ui, b, d, edit, &names, acts);
    ui.add_space(10.0);
    fields(ui, b, &item, d, edit, acts);
    if d.calendar.is_some() {
        ui.add_space(8.0);
        calendar(ui, d);
    }
    ui.add_space(12.0);
    widgets::caption(ui, t!("tasks.notes"));
    ui.add_space(2.0);
    let r = ui.add(
        TextEdit::multiline(&mut d.draft.n)
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .char_limit(sealed::NOTES_MAX)
            .interactive(edit)
            .hint_text(egui::RichText::new(t!("tasks.notes_hint")).color(FAINT()))
            .margin(Margin::symmetric(10, 8))
            .background_color(BG1()),
    );
    if r.changed() {
        d.edited = Some(Instant::now());
    }
    ui.add_space(12.0);
    checklist(ui, d, edit);
    ui.add_space(12.0);
    let who = |uid: i64| {
        let u = core.user(uid);
        server.map_or_else(|| u.name().to_owned(), |s| s.name_of(&u).to_owned())
    };
    let when = |ms: i64| super::chat::fmt_time(ms);
    if item.created_by != 0 {
        ui.label(
            egui::RichText::new(tf!(
                "tasks.created",
                name = who(item.created_by),
                when = when(item.created)
            ))
            .font(theme::small())
            .color(FAINT()),
        );
    }
    if item.rev > 1 && item.updated_by != 0 {
        ui.label(
            egui::RichText::new(tf!(
                "tasks.updated",
                name = who(item.updated_by),
                when = when(item.updated)
            ))
            .font(theme::small())
            .color(FAINT()),
        );
    }
    super::modals::foot(ui, |ui| {
        if Button::ghost(t!("common.close")).show(ui).clicked() {
            acts.later(Core::close_modal);
        }
        if edit
            && Button::danger(t!("tasks.delete_task")).show(ui).clicked()
            && let Some(iid) = sealed::id_bytes(&d.iid)
        {
            let text = tf!("tasks.delete_task_body", name = d.draft.t);
            acts.later(move |c| {
                c.confirm(
                    t!("tasks.delete_task"),
                    &text,
                    t!("tasks.delete_task"),
                    Action::DeleteTaskItem { cid, iid },
                );
            });
        }
    });
}

/// Whom the task is assigned to, and the readers to pick from.
fn people(
    ui: &mut Ui,
    core: &Core,
    b: &Board,
    server: Option<&Server>,
    d: &mut TaskDialog,
    edit: bool,
) {
    let name = |u: &User| server.map_or_else(|| u.name().to_owned(), |s| s.name_of(u).to_owned());
    widgets::caption(ui, t!("tasks.assigned"));
    ui.add_space(2.0);
    let mut remove = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if d.draft.a.is_empty() && !edit {
            ui.label(egui::RichText::new(t!("tasks.nobody")).color(FAINT()));
        }
        for &uid in &d.draft.a {
            let u = core.user(uid);
            let g = ui
                .painter()
                .layout_no_wrap(name(&u), theme::small(), TEXT());
            let w = 26.0 + g.size().x + if edit { 22.0 } else { 10.0 };
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(14), BG3());
            widgets::paint_avatar(
                ui,
                core,
                &u,
                Rect::from_center_size(
                    pos2(rect.left() + 14.0, rect.center().y),
                    Vec2::splat(22.0),
                ),
                false,
                BG3(),
            );
            ui.painter().galley(
                pos2(rect.left() + 30.0, rect.center().y - g.size().y / 2.0),
                g,
                TEXT(),
            );
            if edit {
                let x = Rect::from_center_size(
                    pos2(rect.right() - 12.0, rect.center().y),
                    Vec2::splat(12.0),
                );
                Icon::X
                    .image(12.0, if resp.hovered() { TEXT() } else { FAINT() })
                    .paint_at(ui, x);
                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                    remove = Some(uid);
                }
            }
        }
        if edit
            && widgets::icon_button(ui, Icon::UserPlus, 28.0, Ib::Normal, t!("tasks.assign"))
                .clicked()
        {
            d.people = !d.people;
        }
    });
    if let Some(uid) = remove {
        d.draft.a.retain(|u| *u != uid);
        d.edited = None;
    }
    if !(d.people && edit) {
        return;
    }
    ui.add_space(6.0);
    let mut readers: Vec<User> = b.readers.iter().map(|u| core.user(*u)).collect();
    readers.sort_by_key(|u| name(u).to_lowercase());
    Frame::new()
        .fill(BG1())
        .corner_radius(CornerRadius::same(RADIUS_MD))
        .inner_margin(Margin::same(6))
        .show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt(("pessoas", d.cid))
                .max_height(220.0)
                .show(ui, |ui| {
                    for u in &readers {
                        let on = d.draft.a.contains(&u.id);
                        let (rect, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                        crate::smoke::target(|| format!("pessoa:{}", u.username), rect);
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(RADIUS_SM), BG3());
                        }
                        widgets::paint_avatar(
                            ui,
                            core,
                            u,
                            Rect::from_center_size(
                                pos2(rect.left() + 18.0, rect.center().y),
                                Vec2::splat(24.0),
                            ),
                            false,
                            BG1(),
                        );
                        ui.painter().text(
                            pos2(rect.left() + 38.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            name(u),
                            theme::body(),
                            TEXT(),
                        );
                        if on {
                            Icon::Check.image(16.0, ACCENT()).paint_at(
                                ui,
                                Rect::from_center_size(
                                    pos2(rect.right() - 16.0, rect.center().y),
                                    Vec2::splat(16.0),
                                ),
                            );
                        }
                        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            if on {
                                d.draft.a.retain(|x| *x != u.id);
                            } else if d.draft.a.len() < sealed::PEOPLE_MAX {
                                d.draft.a.push(u.id);
                            }
                            d.edited = None;
                        }
                    }
                });
        });
}

/// A label's chip; `on` shows its tick.
fn chip(ui: &mut Ui, name: &str, color: Color32, on: bool) -> egui::Response {
    let ink = ink_on(color);
    let text = if on {
        format!("✓ {name}")
    } else {
        name.to_owned()
    };
    let g = ui.painter().layout_no_wrap(text, theme::bold(12.0), ink);
    let (rect, resp) = ui.allocate_exact_size(vec2(g.size().x + 16.0, 24.0), Sense::click());
    let fill = if resp.hovered() {
        theme::mix(color, Color32::WHITE, 0.15)
    } else {
        color
    };
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    ui.painter().galley(rect.center() - g.size() / 2.0, g, ink);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

/// The task's labels, and the board's 25 to pick from (and name).
fn labels(
    ui: &mut Ui,
    b: &Board,
    d: &mut TaskDialog,
    edit: bool,
    names: &[String],
    acts: &mut Acts,
) {
    widgets::caption(ui, t!("tasks.labels"));
    ui.add_space(2.0);
    let mut toggle = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        if d.draft.l.is_empty() && !edit {
            ui.label(egui::RichText::new(t!("tasks.no_labels")).color(FAINT()));
        }
        for &i in &d.draft.l {
            let r = chip(ui, &label_name(names, i), label_color(i), false);
            if edit && r.on_hover_text(t!("tasks.remove_label")).clicked() {
                toggle = Some(i);
            }
        }
        if edit {
            let r = widgets::icon_button(ui, Icon::Tag, 28.0, Ib::Normal, t!("tasks.add_label"));
            crate::smoke::target(|| "rotulos".to_owned(), r.rect);
            if r.clicked() {
                d.labels = !d.labels;
                d.naming = false;
            }
        }
    });
    if d.labels && edit {
        ui.add_space(6.0);
        Frame::new()
            .fill(BG1())
            .corner_radius(CornerRadius::same(RADIUS_MD))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                if d.naming {
                    egui::Grid::new(("nomes-rotulos", d.cid))
                        .num_columns(2)
                        .spacing(vec2(10.0, 6.0))
                        .show(ui, |ui| {
                            for (i, name) in d.names.iter_mut().enumerate() {
                                let c = label_color(i as u8);
                                let (r, _) =
                                    ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                ui.painter().circle_filled(r.center(), 7.0, c);
                                let hint = label_name(&[], i as u8);
                                let r = ui.add(
                                    TextEdit::singleline(name)
                                        .char_limit(sealed::LABEL_NAME_MAX)
                                        .desired_width(260.0)
                                        .hint_text(egui::RichText::new(hint).color(FAINT()))
                                        .background_color(BG0()),
                                );
                                crate::smoke::target(|| format!("nome-rotulo:{i}"), r.rect);
                                ui.end_row();
                            }
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if Button::primary(t!("tasks.save_label_names"))
                            .small()
                            .show(ui)
                            .clicked()
                        {
                            let (cid, list) = (d.cid, d.names.clone());
                            acts.later(move |c| c.name_labels(cid, list));
                            d.naming = false;
                        }
                        if Button::ghost(t!("common.cancel"))
                            .small()
                            .show(ui)
                            .clicked()
                        {
                            d.naming = false;
                        }
                    });
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for i in 0..sealed::LABELS as u8 {
                        let on = d.draft.l.contains(&i);
                        let r = chip(ui, &label_name(names, i), label_color(i), on);
                        crate::smoke::target(|| format!("rotulo:{i}"), r.rect);
                        if r.clicked() {
                            toggle = Some(i);
                        }
                    }
                });
                ui.add_space(8.0);
                if widgets::link(ui, t!("tasks.edit_label_names")).clicked() {
                    d.naming = true;
                    d.names = b.label_names();
                }
            });
    }
    if let Some(i) = toggle {
        if let Some(at) = d.draft.l.iter().position(|x| *x == i) {
            d.draft.l.remove(at);
        } else {
            d.draft.l.push(i);
            d.draft.l.sort_unstable();
        }
        d.edited = None;
    }
}

/// Column, progress, priority and the two dates, two to a row.
fn fields(
    ui: &mut Ui,
    b: &Board,
    item: &TaskItem,
    d: &mut TaskDialog,
    edit: bool,
    acts: &mut Acts,
) {
    let cid = d.cid;
    let buckets = b.buckets();
    let names: Vec<String> = buckets
        .iter()
        .map(|c| b.shown(&c.id).map(|x| x.t.clone()).unwrap_or_default())
        .collect();
    let at = buckets
        .iter()
        .position(|c| c.id == item.parent)
        .unwrap_or(0);
    let mut column = at;
    let progress_now = PROGRESS
        .iter()
        .position(|p| *p == progress_step(d.draft.p))
        .unwrap_or(0);
    let mut progress = progress_now;
    let prio_now = PRIOS
        .iter()
        .position(|(p, _)| *p == prio(d.draft.pr))
        .unwrap_or(2);
    let mut priority = prio_now;
    ui.columns(2, |cols| {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        combo(
            &mut cols[0],
            ("tarefa-coluna", cid),
            t!("tasks.column"),
            &names,
            &mut column,
            edit,
        );
        let options: Vec<&str> = PROGRESS.iter().map(|p| progress_label(*p)).collect();
        combo(
            &mut cols[1],
            ("tarefa-progresso", cid),
            t!("tasks.progress"),
            &options,
            &mut progress,
            edit,
        );
    });
    ui.columns(2, |cols| {
        let options: Vec<&str> = PRIOS.iter().map(|(p, _)| prio_label(*p)).collect();
        combo(
            &mut cols[0],
            ("tarefa-prioridade", cid),
            t!("tasks.priority"),
            &options,
            &mut priority,
            edit,
        );
    });
    ui.columns(2, |cols| {
        date_button(&mut cols[0], d, DateField::Start, edit);
        date_button(&mut cols[1], d, DateField::Due, edit);
    });
    if progress != progress_now {
        d.draft.p = PROGRESS[progress];
        d.edited = None;
    }
    if priority != prio_now {
        d.draft.pr = PRIOS[priority].1;
        d.edited = None;
    }
    if column != at
        && let Some(to) = buckets.get(column).map(|c| c.id.clone())
    {
        // To the top of that column.
        let first = b.tasks_in(&to).first().map(|t| t.id.clone());
        let iid = d.iid.clone();
        acts.later(move |c| c.place_item(cid, &iid, &to, first.as_deref()));
    }
}

/// A labelled choice among `options`; true when it changed.
fn combo(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    options: &[&str],
    value: &mut usize,
    edit: bool,
) -> bool {
    widgets::caption(ui, label);
    ui.add_space(2.0);
    let before = *value;
    ui.add_enabled_ui(edit, |ui| {
        ComboBox::from_id_salt(id)
            .width(ui.available_width())
            .selected_text(options.get(before).copied().unwrap_or_default())
            .show_ui(ui, |ui| {
                for (i, o) in options.iter().enumerate() {
                    ui.selectable_value(value, i, *o);
                }
            });
    });
    ui.add_space(10.0);
    *value != before
}

/// A date's button: the date (or "any time"), opening the calendar.
fn date_button(ui: &mut Ui, d: &mut TaskDialog, field: DateField, edit: bool) {
    let (label, any) = match field {
        DateField::Start => (t!("tasks.start"), t!("tasks.start_any")),
        DateField::Due => (t!("tasks.due"), t!("tasks.due_any")),
    };
    let day = date_of(match field {
        DateField::Start => &d.draft.s,
        DateField::Due => &d.draft.d,
    });
    widgets::caption(ui, label);
    ui.add_space(2.0);
    let text = day.map_or_else(|| any.to_owned(), long_date);
    let late = field == DateField::Due && day.is_some_and(|x| x < today()) && !d.draft.done();
    let (rect, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), 36.0),
        if edit { Sense::click() } else { Sense::hover() },
    );
    let key = if field == DateField::Start {
        "inicio"
    } else {
        "conclusao"
    };
    crate::smoke::target(|| format!("data:{key}"), rect);
    let open = d.calendar.is_some_and(|(f, _)| f == field);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(RADIUS_MD),
        if resp.hovered() || open { BG3() } else { BG1() },
    );
    let ink = if late {
        DANGER
    } else if day.is_some() {
        TEXT()
    } else {
        FAINT()
    };
    Icon::Calendar.image(icons::SMALL, ink).paint_at(
        ui,
        Rect::from_center_size(
            pos2(rect.left() + 18.0, rect.center().y),
            Vec2::splat(icons::SMALL),
        ),
    );
    ui.painter().text(
        pos2(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        theme::body(),
        ink,
    );
    if edit && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        d.calendar = if open {
            None
        } else {
            let shown = day.unwrap_or_else(today);
            Some((field, shown.with_day(1).unwrap_or(shown)))
        };
    }
}

/// The month to pick a date from.
fn calendar(ui: &mut Ui, d: &mut TaskDialog) {
    let Some((field, month)) = d.calendar else {
        return;
    };
    let today = today();
    let chosen = date_of(match field {
        DateField::Start => &d.draft.s,
        DateField::Due => &d.draft.d,
    });
    let mut pick: Option<Option<NaiveDate>> = None;
    let mut shown = month;
    Frame::new()
        .fill(BG1())
        .corner_radius(CornerRadius::same(RADIUS_MD))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            let cell = vec2(40.0, 30.0);
            ui.horizontal(|ui| {
                let back = widgets::icon_button(ui, Icon::Left, 28.0, Ib::Bare, "");
                crate::smoke::target(|| "mes:anterior".to_owned(), back.rect);
                if back.clicked()
                    && let Some(m) = month.checked_sub_months(chrono::Months::new(1))
                {
                    shown = m;
                }
                let name = crate::lang::lookup(&format!("month.{}", month.month())).unwrap_or("");
                let mut name = name.to_owned();
                if let Some(first) = name.get(..1) {
                    name = first.to_uppercase() + &name[1..];
                }
                ui.label(
                    egui::RichText::new(tf!("tasks.month_year", month = name, year = month.year()))
                        .font(theme::bold(14.0))
                        .color(TEXT()),
                );
                let next = widgets::icon_button(ui, Icon::Right, 28.0, Ib::Bare, "");
                crate::smoke::target(|| "mes:seguinte".to_owned(), next.rect);
                if next.clicked()
                    && let Some(m) = month.checked_add_months(chrono::Months::new(1))
                {
                    shown = m;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if chosen.is_some() && widgets::link(ui, t!("tasks.remove_date")).clicked() {
                        pick = Some(None);
                    }
                    if widgets::link(ui, t!("tasks.due_today")).clicked() {
                        pick = Some(Some(today));
                    }
                });
            });
            ui.add_space(6.0);
            let days: Vec<&str> = t!("tasks.weekdays").split_whitespace().collect();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                for name in days.iter().take(7) {
                    let (r, _) = ui.allocate_exact_size(cell, Sense::hover());
                    ui.painter().text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        *name,
                        theme::bold(12.0),
                        FAINT(),
                    );
                }
            });
            let offset = u64::from(month.weekday().num_days_from_sunday());
            let first = month - chrono::Days::new(offset);
            for week in 0..6u64 {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for wd in 0..7u64 {
                        let day = first + chrono::Days::new(week * 7 + wd);
                        let (r, resp) = ui.allocate_exact_size(cell, Sense::click());
                        if day.month() != month.month() {
                            continue;
                        }
                        let selected = chosen == Some(day);
                        if selected {
                            ui.painter().rect_filled(
                                r.shrink(2.0),
                                CornerRadius::same(RADIUS_SM),
                                ACCENT(),
                            );
                        } else if resp.hovered() {
                            ui.painter().rect_filled(
                                r.shrink(2.0),
                                CornerRadius::same(RADIUS_SM),
                                BG3(),
                            );
                        }
                        if day == today && !selected {
                            ui.painter().rect_stroke(
                                r.shrink(2.0),
                                CornerRadius::same(RADIUS_SM),
                                Stroke::new(1.0, ACCENT()),
                                StrokeKind::Inside,
                            );
                        }
                        let ink = if selected { ACCENT_INK() } else { TEXT() };
                        ui.painter().text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            day.day().to_string(),
                            theme::body(),
                            ink,
                        );
                        crate::smoke::target(|| format!("dia:{}", day.format("%Y-%m-%d")), r);
                        if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                            pick = Some(Some(day));
                        }
                    }
                });
            }
        });
    if let Some(day) = pick {
        let text = day
            .map(|x| x.format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        match field {
            DateField::Start => d.draft.s = text,
            DateField::Due => d.draft.d = text,
        }
        d.calendar = None;
        d.edited = None;
    } else if shown != month {
        d.calendar = Some((field, shown));
    }
}

/// The checklist: its items, ticked or not, and the next one.
fn checklist(ui: &mut Ui, d: &mut TaskDialog, edit: bool) {
    let done = d.draft.c.iter().filter(|c| c.k).count();
    let all = d.draft.c.len();
    let title = if all > 0 {
        format!("{} · {done}/{all}", t!("tasks.checklist"))
    } else {
        t!("tasks.checklist").to_owned()
    };
    widgets::caption(ui, &title);
    ui.add_space(2.0);
    let mut remove = None;
    let mut clicked = false;
    let mut typed = false;
    for (i, c) in d.draft.c.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(edit, Checkbox::without_text(&mut c.k))
                .changed()
            {
                clicked = true;
            }
            let w = ui.available_width() - if edit { 36.0 } else { 0.0 };
            let r = ui.add(
                TextEdit::singleline(&mut c.t)
                    .desired_width(w)
                    .char_limit(sealed::TITLE_MAX)
                    .interactive(edit)
                    .margin(Margin::symmetric(8, 5))
                    .background_color(if c.k { BG1() } else { BG0() })
                    .text_color(if c.k { MUTED() } else { TEXT() }),
            );
            if r.changed() {
                typed = true;
            }
            if edit
                && widgets::icon_button(ui, Icon::X, 28.0, Ib::Bare, t!("tasks.remove_item"))
                    .clicked()
            {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        d.draft.c.remove(i);
        clicked = true;
    }
    if edit && all < sealed::CHECKS_MAX {
        let r = widgets::input(
            ui,
            &mut d.new_check,
            sealed::TITLE_MAX,
            false,
            t!("tasks.add_item"),
        );
        crate::smoke::target(|| "novo-item".to_owned(), r.rect);
        if super::modals::submitted(ui, &r) && !d.new_check.trim().is_empty() {
            d.draft.c.push(Check {
                i: sealed::check_id(),
                t: d.new_check.trim().to_owned(),
                k: false,
            });
            d.new_check.clear();
            clicked = true;
            r.request_focus();
        }
    }
    if clicked {
        d.edited = None;
    } else if typed {
        d.edited = Some(Instant::now());
    }
}

/// Smoke tests and the board's settings find a task by its title.
pub fn find_task(b: &Board, title: &str) -> Option<String> {
    b.tasks()
        .into_iter()
        .find(|t| b.shown(&t.id).is_some_and(|x| x.t == title))
        .map(|t| t.id.clone())
}

/// A column by its name.
pub fn find_bucket(b: &Board, name: &str) -> Option<String> {
    b.buckets()
        .into_iter()
        .find(|c| b.shown(&c.id).is_some_and(|x| x.t == name))
        .map(|c| c.id.clone())
}

/// What the tests read of a board (smoke.rs).
pub fn report(core: &Core, cid: i64) -> serde_json::Value {
    let Some(b) = core.boards.get(&cid) else {
        return serde_json::Value::Null;
    };
    let names = b.label_names();
    let columns: Vec<serde_json::Value> = b
        .buckets()
        .into_iter()
        .map(|c| {
            let tasks: Vec<serde_json::Value> = b
                .tasks_in(&c.id)
                .into_iter()
                .map(|t| match b.shown(&t.id) {
                    Some(x) => serde_json::json!({
                        "title": x.t, "progress": x.p, "priority": x.pr, "start": x.s, "due": x.d,
                        "assigned": x.a.iter().map(|u| core.user(*u).username).collect::<Vec<_>>(),
                        "labels": x.l.iter().map(|i| label_name(&names, *i)).collect::<Vec<_>>(),
                        "checklist": x.c.iter().map(|c| serde_json::json!({ "text": c.t, "done": c.k })).collect::<Vec<_>>(),
                        "notes": x.n.chars().count(),
                        "rev": t.rev,
                        "by": core.user(t.updated_by).username,
                    }),
                    None => serde_json::json!({ "locked": format!("{:?}", t.seal) }),
                })
                .collect();
            serde_json::json!({
                "name": b.shown(&c.id).map(|x| x.t.clone()),
                "tasks": tasks,
            })
        })
        .collect();
    serde_json::json!({
        "loaded": b.loaded,
        "error": b.error,
        "kid": b.kid,
        "readable": b.readable(&core.e2e),
        "edit": b.edit,
        "readers": b.readers.len(),
        "holders": b.holders.len(),
        "group": b.ui.group.key(),
        "mine": b.ui.mine,
        "labelNames": b.shown(SETTINGS).map(|x| x.ln.clone()),
        "columns": columns,
        "pending": b.local.len(),
    })
}
