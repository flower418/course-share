//! 全部课程: browse every course with recordings at the school (the
//! onlineroomse catalog), open one, and download its replays.

use crate::app::{AppState, NavState, Tab};
use crate::blackboard::Replay;
use crate::catalog::{self, CatalogCourse};
use crate::config::AppConfig;
use crate::http::Http;
use crate::smooth_scroll::SmoothTarget;
use crate::theme::tone;
use crate::ui::{detail, title, BORDER, MUTED, PRIMARY, PRIMARY_SOFT, TEXT};
use crate::ui_courses::ReplayPanel;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::checkbox::Checkbox;
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_component::spinner::Spinner;
use gpui_component::{Disableable as _, IndexPath, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    div, px, uniform_list, AnyElement, Context, ElementId, Entity, FontWeight, IntoElement,
    UniformListScrollHandle, Window,
};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// The current term's catalog is refreshed (recent days, and lesson counts)
/// when the tab opens and it is older than this. Past terms do not change.
const CATALOG_STALE_SECS: i64 = 6 * 3600;
const RECENT_SYNC_DAYS: i64 = 14;
const ALL_COLLEGES: &str = "全部学院";

pub(crate) type CatalogSelect = Entity<SelectState<SearchableVec<String>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudentKind {
    All,
    Undergrad,
    Graduate,
}

/// How much of the school schedule a sync re-reads before filling in
/// colleges and lesson counts.
#[derive(Clone, Copy)]
pub(crate) enum DaySync {
    Skip,
    Recent,
    Full,
}

impl AppState {
    /// The replays the visible table shows: the open catalog course's on the
    /// 全部课程 tab, otherwise the selected enrolled course's.
    pub(crate) fn current_replays(&self) -> &[Replay] {
        if self.tab == Tab::AllCourses && self.catalog_open.is_some() {
            &self.catalog_replays
        } else {
            &self.replays
        }
    }

    pub(crate) fn open_all_courses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_to(
            NavState {
                tab: Tab::AllCourses,
                selected_course: self.selected_course,
                catalog_open: None,
            },
            window,
            cx,
        );
    }

    pub(crate) fn select_catalog_course(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_to(
            NavState {
                tab: Tab::AllCourses,
                selected_course: self.selected_course,
                catalog_open: Some(key),
            },
            window,
            cx,
        );
    }

    fn online_http(&self) -> anyhow::Result<Http> {
        match self.http.clone() {
            Some(http) => Ok(http),
            None => Http::new(AppConfig::cookie_path()),
        }
    }

    fn saved_login(&self, cx: &Context<Self>) -> (String, String) {
        (
            self.username.read(cx).value().trim().to_string(),
            self.password.read(cx).value().to_string(),
        )
    }

    /// Show the cached catalog right away, then refresh it in the background
    /// if it is missing, old, or lacks colleges and lesson counts.
    pub(crate) fn load_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog_loaded {
            return;
        }
        self.catalog_loaded = true;
        let term = self.catalog_term.clone();
        self.run_blocking(
            window,
            cx,
            {
                let term = term.clone();
                move || catalog::load_cache_file(&term)
            },
            move |this, cache, window, cx| {
                if this.catalog_term != term {
                    return;
                }
                let (courses, updated_at) = cache
                    .map(|file| (file.courses, file.updated_at))
                    .unwrap_or_default();
                let incomplete = courses.iter().any(|course| course.overview_at == 0);
                this.apply_catalog_courses(&courses, window, cx);
                this.catalog_synced_at = updated_at;
                let current = term == crate::cli::current_term();
                let stale = catalog::now_secs() - updated_at > CATALOG_STALE_SECS;
                if courses.is_empty() {
                    this.sync_catalog(DaySync::Full, window, cx);
                } else if current && stale {
                    this.sync_catalog(DaySync::Recent, window, cx);
                } else if incomplete {
                    this.sync_catalog(DaySync::Skip, window, cx);
                }
                cx.notify();
            },
        );
    }

    /// Re-read the school's schedule for the selected term, then fill in the
    /// college and lesson count of each course.
    pub(crate) fn sync_catalog(&mut self, days: DaySync, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog_syncing {
            return;
        }
        let http = match self.online_http() {
            Ok(http) => http,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        let (username, password) = self.saved_login(cx);
        let term = self.catalog_term.clone();
        let current = term == crate::cli::current_term();
        let progress = self.catalog_progress.clone();
        progress.store(0, Ordering::Relaxed);
        self.catalog_syncing = true;
        self.status = match days {
            DaySync::Full => format!("正在读取 {} 的全部课程…", catalog::term_label(&term)),
            _ => "正在更新全部课程…".to_string(),
        };
        let snapshot = self.catalog_snapshot.clone();
        snapshot.lock().unwrap().take();
        // Repaint the progress counter while the sync runs, and show courses
        // as they arrive instead of only at the end.
        cx.spawn_in(window, {
            let term = term.clone();
            async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let syncing = this
                    .update_in(cx, |this, window, cx| {
                        let partial = this.catalog_snapshot.lock().unwrap().take();
                        if let Some(courses) = partial.filter(|_| this.catalog_term == term) {
                            this.apply_catalog_courses(&courses, window, cx);
                        }
                        cx.notify();
                        this.catalog_syncing
                    })
                    .unwrap_or(false);
                if !syncing {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            {
                let term = term.clone();
                move || {
                    let http = catalog::ensure_online_session(http, &username, &password)?;
                    let cached = catalog::load_cache_file(&term)
                        .map(|file| file.courses)
                        .unwrap_or_default();
                    let publish = |courses: &[catalog::CachedCourse]| {
                        *snapshot.lock().unwrap() = Some(courses.to_vec());
                    };
                    let mut courses = match days {
                        DaySync::Skip => cached,
                        DaySync::Recent => {
                            catalog::sync_term(&http, &term, cached, Some(RECENT_SYNC_DAYS))?
                        }
                        DaySync::Full => catalog::sync_term(&http, &term, cached, None)?,
                    };
                    // Lesson counts of the running term grow every week.
                    publish(&courses);
                    let refresh = current.then_some(CATALOG_STALE_SECS);
                    catalog::enrich_overview(&http, &term, &mut courses, refresh, &progress, &publish);
                    anyhow::Ok((http, courses))
                }
            },
            move |this, result, window, cx| {
                this.catalog_syncing = false;
                if this.catalog_term != term {
                    // The term changed while this ran: load the new one.
                    this.catalog_loaded = false;
                    this.load_catalog(window, cx);
                    return;
                }
                match result {
                    Ok((http, courses)) => {
                        this.http = Some(http);
                        this.catalog_snapshot.lock().unwrap().take();
                        this.apply_catalog_courses(&courses, window, cx);
                        this.catalog_synced_at = catalog::now_secs();
                        this.status = format!("全部课程 {} 门", this.visible_catalog_count());
                    }
                    Err(error) => {
                        this.status = "更新全部课程失败".to_string();
                        this.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            },
        );
    }

    /// Show `courses` as the catalog. The pickers are rebuilt only when the
    /// set of colleges changed, so an open dropdown survives partial updates.
    fn apply_catalog_courses(
        &mut self,
        courses: &[catalog::CachedCourse],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let colleges = |catalog: &[CatalogCourse]| {
            catalog
                .iter()
                .map(|course| course.college.clone())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let before = colleges(&self.catalog);
        self.catalog = catalog::group_courses(courses);
        if self.catalog_term_select.is_none() || colleges(&self.catalog) != before {
            self.rebuild_catalog_selects(window, cx);
        }
    }

    pub(crate) fn set_catalog_term(&mut self, term: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog_term == term {
            return;
        }
        self.catalog_term = term;
        self.catalog.clear();
        self.catalog_open = None;
        self.catalog_replays.clear();
        self.catalog_synced_at = 0;
        self.catalog_scroll = UniformListScrollHandle::new();
        self.catalog_loaded = false;
        self.load_catalog(window, cx);
        cx.notify();
    }

    fn set_catalog_kind(&mut self, kind: StudentKind, cx: &mut Context<Self>) {
        self.catalog_kind = kind;
        self.catalog_scroll = UniformListScrollHandle::new();
        cx.notify();
    }

    fn make_catalog_select(
        &mut self,
        options: Vec<String>,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_pick: impl Fn(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
    ) -> CatalogSelect {
        let selected = options
            .iter()
            .position(|option| option == current)
            .map(IndexPath::new);
        let state = cx.new(|cx| {
            SelectState::new(SearchableVec::new(options), selected, window, cx).searchable(true)
        });
        cx.subscribe_in(
            &state,
            window,
            move |this, _state, event: &SelectEvent<SearchableVec<String>>, window, cx| {
                let SelectEvent::Confirm(value) = event;
                if let Some(value) = value.clone() {
                    on_pick(this, value, window, cx);
                }
            },
        )
        .detach();
        state
    }

    /// (Re)create the term and college pickers; colleges come from the
    /// loaded catalog.
    pub(crate) fn rebuild_catalog_selects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terms: Vec<String> = catalog::known_terms()
            .iter()
            .map(|term| catalog::term_label(term))
            .collect();
        let current_term = catalog::term_label(&self.catalog_term);
        self.catalog_term_select = Some(self.make_catalog_select(
            terms,
            &current_term,
            window,
            cx,
            |_this, label, window, cx| {
                let term = catalog::known_terms()
                    .into_iter()
                    .find(|term| catalog::term_label(term) == label);
                if let Some(term) = term {
                    cx.defer_in(window, move |this, window, cx| {
                        this.set_catalog_term(term, window, cx)
                    });
                }
            },
        ));

        let mut colleges: Vec<String> = self
            .catalog
            .iter()
            .map(|course| course.college.clone())
            .filter(|college| !college.is_empty())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if !self.catalog_college.is_empty() && !colleges.contains(&self.catalog_college) {
            self.catalog_college.clear();
        }
        colleges.insert(0, ALL_COLLEGES.to_string());
        let current_college = if self.catalog_college.is_empty() {
            ALL_COLLEGES.to_string()
        } else {
            self.catalog_college.clone()
        };
        self.catalog_college_select = Some(self.make_catalog_select(
            colleges,
            &current_college,
            window,
            cx,
            |this, college, _window, cx| {
                this.catalog_college = if college == ALL_COLLEGES {
                    String::new()
                } else {
                    college
                };
                this.catalog_scroll = UniformListScrollHandle::new();
                cx.notify();
            },
        ));
    }

    pub(crate) fn open_catalog_course(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab = Tab::AllCourses;
        self.catalog_open = Some(key.clone());
        self.catalog_replays.clear();
        self.selected_replays.clear();
        self.error = None;
        // Lessons seen before show at once; ask the school only when they
        // may have changed since.
        if let Some(cached) = catalog::cached_replays(&self.catalog_term, &key) {
            self.catalog_replays = cached.replays;
            if catalog::replays_fresh(&self.catalog_term, cached.fetched_at) {
                cx.notify();
                return;
            }
            self.fetch_catalog_replays(true, window, cx);
            return;
        }
        self.fetch_catalog_replays(false, window, cx);
    }

    /// 刷新: always ask the school.
    pub(crate) fn reload_catalog_course(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fetch_catalog_replays(false, window, cx);
    }

    /// Load the open course's replays from the school and cache them. A
    /// `quiet` fetch refreshes replays already on screen: no spinner, and a
    /// failure keeps what is shown.
    fn fetch_catalog_replays(&mut self, quiet: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.catalog_open.clone() else {
            return;
        };
        let Some(course) = self.catalog.iter().find(|course| course.key == key).cloned() else {
            // Opened through history before the catalog finished loading.
            if !self.catalog_loaded {
                self.load_catalog(window, cx);
            }
            return;
        };
        let http = match self.online_http() {
            Ok(http) => http,
            Err(error) => {
                if !quiet {
                    self.error = Some(format!("{error:#}"));
                }
                cx.notify();
                return;
            }
        };
        let (username, password) = self.saved_login(cx);
        if !quiet {
            self.catalog_replays_loading = true;
            self.error = None;
        }
        cx.notify();
        let ids = course.ids.clone();
        let term = self.catalog_term.clone();
        self.run_blocking(
            window,
            cx,
            {
                let key = key.clone();
                move || {
                    let http = catalog::ensure_online_session(http, &username, &password)?;
                    let replays = catalog::course_replays(&http, &ids)?;
                    catalog::store_replays(&term, &key, &replays);
                    anyhow::Ok((http, replays))
                }
            },
            move |this, result, _window, cx| {
                if this.catalog_open.as_deref() != Some(key.as_str()) {
                    return;
                }
                if !quiet {
                    this.catalog_replays_loading = false;
                }
                match result {
                    Ok((http, replays)) => {
                        this.http = Some(http);
                        this.status = format!("《{}》{} 节回放", course.title, replays.len());
                        this.catalog_replays = replays;
                    }
                    Err(error) if !quiet => {
                        this.error = Some(format!("加载回放失败：{error:#}"));
                    }
                    Err(_) => {}
                }
                cx.notify();
            },
        );
    }

    /// Indices into `catalog` that match the search box and are not hidden.
    fn visible_catalog(&self, cx: &Context<Self>) -> Vec<usize> {
        let query = self.catalog_search.read(cx).value().trim().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        self.catalog
            .iter()
            .enumerate()
            .filter(|(_, course)| words.iter().all(|word| course.haystack.contains(word)))
            .filter(|(_, course)| match self.catalog_kind {
                StudentKind::All => true,
                StudentKind::Undergrad => course.undergrad,
                StudentKind::Graduate => course.graduate,
            })
            .filter(|(_, course)| {
                self.catalog_college.is_empty() || course.college == self.catalog_college
            })
            // Unknown counts (not read yet) stay visible.
            .filter(|(_, course)| !self.catalog_only_recorded || course.lessons != Some(0))
            .filter(|(_, course)| !self.is_course_hidden(&course.key, &course.title))
            .map(|(index, _)| index)
            .collect()
    }

    fn visible_catalog_count(&self) -> usize {
        self.catalog
            .iter()
            .filter(|course| !self.is_course_hidden(&course.key, &course.title))
            .count()
    }

    pub(crate) fn all_courses_entry(&self, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.tab == Tab::AllCourses;
        div()
            .id("sidebar-all-courses")
            .h(px(40.0))
            .flex_none()
            .px_4()
            .m_2()
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .rounded_sm()
            .when(selected, |this| this.bg(tone(PRIMARY_SOFT)))
            .when(!selected, |this| this.hover(|style| style.bg(tone(0xf1f5f9))))
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_all_courses(window, cx);
            }))
            .child(
                div()
                    .text_sm()
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected { tone(PRIMARY) } else { tone(TEXT) })
                    .child("全部课程"),
            )
            .into_any_element()
    }

    pub(crate) fn catalog_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(key) = self.catalog_open.clone() {
            let course = self.catalog.iter().find(|course| course.key == key).cloned();
            let course = course.unwrap_or_else(|| CatalogCourse {
                key: key.clone(),
                ..Default::default()
            });
            let subtitle = [course.teacher.as_str(), course.college.as_str(), course.term.as_str()]
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" · ");
            return div()
                .size_full()
                .flex()
                .child(self.replay_panel(
                    ReplayPanel {
                        table_key: format!("catalog:{}", course.key),
                        title: course.title.clone(),
                        subtitle,
                        hide_key: course.key.clone(),
                        hide_name: course.title.clone(),
                        catalog: true,
                    },
                    window,
                    cx,
                ))
                .into_any_element();
        }
        self.catalog_list(window, cx)
    }

    fn catalog_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.catalog_term_select.is_none() {
            self.rebuild_catalog_selects(window, cx);
        }
        let visible = self.visible_catalog(cx);
        let count = visible.len();
        let synced = if self.catalog_synced_at > 0 {
            chrono::DateTime::from_timestamp(self.catalog_synced_at, 0)
                .map(|time| {
                    time.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M 更新")
                        .to_string()
                })
                .unwrap_or_default()
        } else {
            String::new()
        };
        let progress = if self.catalog_syncing {
            let done = self.catalog_progress.load(Ordering::Relaxed);
            if done > 0 {
                format!("正在读取学院和回放数… {done}")
            } else {
                "正在读取学校课表…".to_string()
            }
        } else {
            synced
        };
        let summary = [format!("{count} 门课程"), progress]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");

        let view = cx.entity().downgrade();
        let courses = self.catalog.clone();
        let rows = visible.clone();
        let list = uniform_list("catalog-list", count, move |range, _, cx| {
            let rows = rows.clone();
            let courses = courses.clone();
            view.update(cx, |this, cx| {
                rows[range]
                    .iter()
                    .filter_map(|index| courses.get(*index))
                    .map(|course| this.catalog_row(course, cx))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        })
        .flex_1()
        .min_h_0()
        .track_scroll(&self.catalog_scroll);
        let viewport = self.smooth_viewport(
            "catalog-list",
            SmoothTarget::uniform(&self.catalog_scroll),
            list,
            cx,
        );

        let empty_hint = if !self.catalog_loaded || (self.catalog_syncing && self.catalog.is_empty()) {
            None
        } else if self.catalog.is_empty() {
            Some("还没有这个学期的课程目录，点「更新目录」从学校读取。")
        } else if count == 0 {
            Some("没有符合条件的课程。")
        } else {
            None
        };

        let kind_button = |id: &'static str, label: &'static str, kind: StudentKind, this: &Self, cx: &mut Context<Self>| {
            let button = Button::new(id).label(label).small();
            let button = if this.catalog_kind == kind {
                button.primary()
            } else {
                button.ghost()
            };
            button.on_click(cx.listener(move |this, _, _, cx| this.set_catalog_kind(kind, cx)))
        };

        let filters = div()
            .flex_none()
            .px_5()
            .pb_3()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .children(self.catalog_term_select.as_ref().map(|state| {
                div().w(px(190.0)).flex_none().child(
                    Select::new(state)
                        .placeholder("学期")
                        .search_placeholder("搜索学期…")
                        .menu_width(px(220.0)),
                )
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(kind_button("catalog-kind-all", "全部", StudentKind::All, self, cx))
                    .child(kind_button("catalog-kind-ug", "本科生", StudentKind::Undergrad, self, cx))
                    .child(kind_button("catalog-kind-grad", "研究生", StudentKind::Graduate, self, cx)),
            )
            .children(self.catalog_college_select.as_ref().map(|state| {
                div().w(px(220.0)).flex_none().child(
                    Select::new(state)
                        .placeholder(ALL_COLLEGES)
                        .search_placeholder("搜索学院…")
                        .menu_width(px(280.0)),
                )
            }))
            .child(
                Checkbox::new("catalog-only-recorded")
                    .label("只看有回放的")
                    .checked(self.catalog_only_recorded)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.catalog_only_recorded = *checked;
                        this.catalog_scroll = UniformListScrollHandle::new();
                        cx.notify();
                    })),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pt_4()
                    .pb_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(title("全部课程"))
                            .child(detail(summary)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(self.catalog_syncing, |this| this.child(Spinner::new().small()))
                            .child(
                                Button::new("catalog-sync")
                                    .label("更新目录")
                                    .disabled(self.catalog_syncing)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.sync_catalog(DaySync::Full, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(filters)
            .child(
                div()
                    .flex_none()
                    .px_5()
                    .pb_3()
                    .child(crate::ui::input_field(&self.catalog_search, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .mx_3()
                    .overflow_hidden()
                    .border_t_1()
                    .border_color(tone(BORDER))
                    .when_some(empty_hint, |this, hint| {
                        this.items_center().justify_center().child(detail(hint))
                    })
                    .when(empty_hint.is_none(), |this| {
                        this.child(viewport).child(crate::ui_scroll::uniform_rail(
                            "catalog-scrollbar",
                            &self.catalog_scroll,
                        ))
                    }),
            )
            .into_any_element()
    }

    fn catalog_row(&self, course: &CatalogCourse, cx: &mut Context<Self>) -> AnyElement {
        let key = course.key.clone();
        let hide_key = course.key.clone();
        let hide_name = course.title.clone();
        let kind = match (course.undergrad, course.graduate) {
            (true, true) => "本科/研究生",
            (true, false) => "本科",
            (false, true) => "研究生",
            _ => "",
        };
        let meta = [course.teacher.as_str(), course.college.as_str(), kind]
            .iter()
            .filter(|part| !part.is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ");
        let lessons = match course.lessons {
            Some(0) => "无回放".to_string(),
            Some(count) => format!("{count} 节回放"),
            None => String::new(),
        };
        div()
            .id(ElementId::Name(format!("catalog-{}", course.key).into()))
            .h(px(52.0))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(tone(0xf1f5f9)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_catalog_course(key.clone(), window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(course.title.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tone(MUTED))
                            .truncate()
                            .child(meta),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(80.0))
                    .text_xs()
                    .text_color(tone(MUTED))
                    .flex()
                    .justify_end()
                    .child(lessons),
            )
            .child(
                Button::new(ElementId::Name(format!("catalog-hide-{}", course.key).into()))
                    .label("不感兴趣")
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.hide_course(hide_key.clone(), hide_name.clone(), cx);
                    })),
            )
            .into_any_element()
    }
}
