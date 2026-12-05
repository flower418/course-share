use crate::app::AppState;
use crate::blackboard::Replay;
use crate::ui::{measured_text_width, BG};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::scroll::{Scrollbar, ScrollbarMode};
use gpui_component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::base::RoundedFrameCover;
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, AnyElement, App, Context, Div, Edges, ElementId, Entity, Hsla, IntoElement, Pixels,
    SharedString, Stateful, WeakEntity, Window,
};

pub(crate) fn cell_padding() -> Edges<Pixels> {
    Edges {
        top: px(4.0),
        bottom: px(4.0),
        left: px(8.0),
        right: px(8.0),
    }
}

fn button_width(window: &Window, labels: &[&str]) -> f32 {
    labels
        .iter()
        .map(|label| measured_text_width(window, label, 14.0))
        .fold(0.0f32, f32::max)
        + 44.0
}

/// Fixed width of the leading checkbox column.
const CHECK_WIDTH: f32 = 52.0;

/// The title column takes whatever the window leaves after the sidebar, the
/// checkbox and the action column, so actions sit at the right edge.
fn fill_title_width(window: &Window, action_width: f32) -> f32 {
    const SIDEBAR: f32 = 300.0;
    const MARGINS: f32 = 16.0 + 24.0; // table margins + scrollbar/slack
    (f32::from(window.viewport_size().width) - SIDEBAR - MARGINS - CHECK_WIDTH - action_width)
        .max(200.0)
}

fn column_for(col_ix: usize, title_width: f32, action_width: f32) -> Column {
    match col_ix {
        0 => Column::new("select", "").width(px(CHECK_WIDTH)),
        1 => Column::new("title", "标题").width(px(title_width)),
        _ => Column::new("actions", "操作").width(px(action_width)),
    }
    .paddings(cell_padding())
    .resizable(false)
    .movable(false)
}

fn header_cell(col_ix: usize, name: SharedString, select_all: Option<AnyElement>) -> AnyElement {
    let cell = div().size_full().flex().items_center();
    match col_ix {
        0 => cell.justify_center().children(select_all).into_any_element(),
        1 => cell.pl_1().child(name).into_any_element(),
        _ => cell.justify_end().pr_3().child(name).into_any_element(),
    }
}

fn striped_row(row_ix: usize, cx: &mut App) -> Stateful<Div> {
    let row = div().id(("row", row_ix));
    if row_ix % 2 == 1 {
        row.bg(cx.theme().tokens.table_even)
    } else {
        row
    }
}

fn title_cell(text: String) -> AnyElement {
    div()
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .pl_1()
        .truncate()
        .child(text)
        .into_any_element()
}

fn action_cell(button: impl IntoElement) -> AnyElement {
    div()
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .justify_end()
        .pr_3()
        .child(button)
        .into_any_element()
}

fn check_cell(checkbox: Checkbox) -> AnyElement {
    div()
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .child(checkbox)
        .into_any_element()
}

pub(crate) struct CourseReplayDelegate {
    rows: Vec<Replay>,
    title_width: f32,
    action_width: f32,
    view: WeakEntity<AppState>,
}

impl CourseReplayDelegate {
    pub(crate) fn new(
        window: &Window,
        rows: Vec<Replay>,
        view: WeakEntity<AppState>,
    ) -> Self {
        let action_width = button_width(window, &["继续下载"]) + 40.0;
        Self {
            rows,
            title_width: fill_title_width(window, action_width),
            action_width,
            view,
        }
    }
}

impl TableDelegate for CourseReplayDelegate {
    fn columns_count(&self, _cx: &App) -> usize {
        3
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        column_for(col_ix, self.title_width, self.action_width)
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let name = self.column(col_ix, cx).name.clone();
        let select_all = (col_ix == 0 && !self.rows.is_empty()).then(|| {
            let ids: Vec<String> = self.rows.iter().map(Replay::identity).collect();
            let all = self
                .view
                .upgrade()
                .map(|app| {
                    let app = app.read(cx);
                    ids.iter().all(|id| app.selected_replays.contains(id))
                })
                .unwrap_or(false);
            let view = self.view.clone();
            Checkbox::new("select-all-replays")
                .checked(all)
                .tooltip("全选")
                .on_click(move |checked, _, cx| {
                    let checked = *checked;
                    let ids = ids.clone();
                    let _ = view.update(cx, |app, cx| app.set_replays_selected(ids, checked, cx));
                })
                .into_any_element()
        });
        header_cell(col_ix, name, select_all)
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        striped_row(row_ix, cx)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(replay) = self.rows.get(row_ix).cloned() else {
            return div().into_any_element();
        };
        let view = self.view.clone();
        match col_ix {
            0 => {
                let id = replay.identity();
                let checked = view
                    .upgrade()
                    .map(|app| app.read(cx).selected_replays.contains(&id))
                    .unwrap_or(false);
                check_cell(
                    Checkbox::new(ElementId::Name(format!("select-{id}").into()))
                        .checked(checked)
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            let ids = vec![id.clone()];
                            let _ = view
                                .update(cx, |app, cx| app.set_replays_selected(ids, checked, cx));
                        }),
                )
            }
            1 => title_cell(replay.sub_title.clone()),
            _ => {
                let (label, tone) = match view.upgrade() {
                    Some(entity) => {
                        let app = entity.read(cx);
                        if app.replay_downloaded(&replay) {
                            ("已下载", "success")
                        } else if app.replay_in_progress(&replay) {
                            ("下载中", "warning")
                        } else if app.replay_has_cache(&replay) {
                            ("继续下载", "primary")
                        } else {
                            ("下载", "primary")
                        }
                    }
                    None => ("下载", "primary"),
                };
                let download_replay = replay.clone();
                let mut download = Button::new(ElementId::Name(
                    format!("download-{}", replay.identity()).into(),
                ))
                .label(label);
                download = match tone {
                    "success" => download.success().disabled(true),
                    "warning" => download.warning().disabled(true),
                    _ => download,
                };
                let download = download.on_click(cx.listener(move |_table, _, window, cx| {
                    let replay = download_replay.clone();
                    let _ = view.update(cx, |app, cx| {
                        app.download_replay(replay, window, cx);
                    });
                }));
                action_cell(download)
            }
        }
    }
}

pub(crate) fn course_table_element(
    state: &Entity<TableState<CourseReplayDelegate>>,
    cx: &App,
) -> AnyElement {
    let horizontal = state.read(cx).horizontal_scroll_handle.clone();
    let table = DataTable::new(state)
        .bordered(false)
        .stripe(false)
        .header_row_height(px(42.0))
        .scrollbar_visible(true, false)
        .with_size(px(48.0));
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .flex_1()
                .min_h_0()
                .mx_2()
                .relative()
                .overflow_hidden()
                .child(table)
                .child(
                    RoundedFrameCover::uniform(px(6.0))
                        .backdrop(Hsla::from(crate::theme::tone(BG))),
                ),
        )
        .child(
            div()
                .mx_2()
                .h(Scrollbar::width())
                .flex_none()
                .child(
                    Scrollbar::horizontal(&horizontal)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always),
                ),
        )
        .into_any_element()
}

pub(crate) fn course_table_key(
    prefix: &str,
    window: &Window,
    rows: &[Replay],
) -> String {
    let mut key = format!("{prefix}|{}", f32::from(window.viewport_size().width) as i32);
    for row in rows {
        key.push_str(&format!("|{}:{}", row.identity(), row.sub_title));
    }
    key
}

impl AppState {
    pub(crate) fn ensure_course_table(
        &mut self,
        window: &mut Window,
        prefix: &str,
        rows: &[Replay],
        cx: &mut Context<Self>,
    ) -> Entity<TableState<CourseReplayDelegate>> {
        let key = course_table_key(prefix, window, rows);
        if self.course_table_key != key || self.course_table.is_none() {
            let rows = rows.to_vec();
            let view = cx.entity().downgrade();
            self.course_table = Some(cx.new(|cx| {
                TableState::new(CourseReplayDelegate::new(window, rows, view), window, cx)
            }));
            self.course_table_key = key;
        }
        self.course_table.clone().unwrap()
    }
}
