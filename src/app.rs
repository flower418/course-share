use crate::auth;
use crate::blackboard::{self, Course, Replay};
use crate::config::AppConfig;
use crate::download::{DownloadControl, DownloadEvent};
use crate::http::Http;
use crate::media;
use crate::replay_table::CourseReplayDelegate;
use crate::smooth_scroll::SmoothTarget;
use gpui_component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::{px, Context, Entity, Pixels, ScrollHandle, Task, UniformListScrollHandle, Window};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Courses,
    AllCourses,
    Settings,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NavState {
    pub(crate) tab: Tab,
    pub(crate) selected_course: Option<usize>,
    pub(crate) catalog_open: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LoginMode {
    Password,
    Cookie,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Courses,
}

enum HaoxueFetch {
    Replays { http: Http, replays: Vec<Replay> },
    Verification(auth::PendingLogin),
}

#[derive(Clone)]
pub struct DownloadTask {
    pub id: String,
    pub title: String,
    pub state: DownloadTaskState,
    pub downloaded: u64,
    pub total: u64,
    pub detail: String,
    pub attempt: u64,
    pub control: Option<Arc<DownloadControl>>,
    pub replay: Replay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadTaskState {
    Queued,
    Downloading,
    Paused,
    Merging,
    Done,
    Skipped,
    Failed,
}

pub struct AppState {
    pub(crate) http: Option<Http>,
    pub(crate) config: AppConfig,
    pub(crate) tab: Tab,
    pub(crate) nav_history: Vec<NavState>,
    pub(crate) nav_index: usize,
    pub(crate) login_mode: LoginMode,
    pub(crate) username: Entity<InputState>,
    pub(crate) password: Entity<InputState>,
    pub(crate) cookie_input: Entity<InputState>,
    pub(crate) download_dir_input: Entity<InputState>,
    pub(crate) ffmpeg_input: Entity<InputState>,
    pub(crate) verification_input: Entity<InputState>,
    pub(crate) pending_login: Option<auth::PendingLogin>,
    pub(crate) captcha_path: Option<PathBuf>,
    pub(crate) course_scroll: UniformListScrollHandle,
    pub(crate) replay_scroll: UniformListScrollHandle,
    pub(crate) collapsed_terms: HashSet<String>,
    pub(crate) collapsed_sections: HashSet<String>,
    pub(crate) busy: bool,
    pub(crate) downloading: bool,
    pub(crate) active_downloads: HashSet<String>,
    pub(crate) status: String,
    pub(crate) error: Option<String>,
    pub(crate) courses: Vec<Course>,
    pub(crate) selected_course: Option<usize>,
    pub(crate) replays: Vec<Replay>,
    pub(crate) course_table: Option<Entity<gpui_component::table::TableState<CourseReplayDelegate>>>,
    pub(crate) course_table_key: String,
    pub(crate) replays_loading: bool,
    /// 全部课程: the school-wide catalog for `catalog_term`.
    pub(crate) catalog: Vec<crate::catalog::CatalogCourse>,
    pub(crate) catalog_term: String,
    pub(crate) catalog_loaded: bool,
    pub(crate) catalog_syncing: bool,
    pub(crate) catalog_synced_at: i64,
    pub(crate) catalog_search: Entity<InputState>,
    pub(crate) catalog_scroll: UniformListScrollHandle,
    /// The catalog course whose replays are shown (by `CatalogCourse::key`).
    pub(crate) catalog_open: Option<String>,
    pub(crate) catalog_replays: Vec<Replay>,
    pub(crate) catalog_replays_loading: bool,
    pub(crate) catalog_kind: crate::ui_catalog::StudentKind,
    pub(crate) catalog_college: String,
    pub(crate) catalog_only_recorded: bool,
    pub(crate) catalog_term_select: Option<crate::ui_catalog::CatalogSelect>,
    pub(crate) catalog_college_select: Option<crate::ui_catalog::CatalogSelect>,
    /// Courses whose college / lesson count were read in the running sync.
    pub(crate) catalog_progress: Arc<std::sync::atomic::AtomicUsize>,
    /// Latest courses from a running catalog sync, shown before it finishes.
    pub(crate) catalog_snapshot: Arc<std::sync::Mutex<Option<Vec<crate::catalog::CachedCourse>>>>,
    pub(crate) replays_loading_label: String,
    pub(crate) pending_haoxue_course: Option<Course>,
    /// Replays ticked in the current course's table (by `Replay::identity`).
    pub(crate) selected_replays: HashSet<String>,
    /// Download folders as last read from disk. Rendering asks for every
    /// visible row whether it is downloaded; without this each repaint did a
    /// `read_dir` per row.
    dir_cache: std::cell::RefCell<HashMap<PathBuf, (std::time::Instant, std::rc::Rc<Vec<media::DirEntryInfo>>)>>,
    pub(crate) update_info: Option<crate::update::UpdateInfo>,
    pub(crate) update_dismissed: bool,
    pub(crate) update_busy: bool,
    pub(crate) update_error: Option<String>,
    #[cfg_attr(debug_assertions, allow(dead_code))]
    pub(crate) update_checked: bool,
    pub(crate) download_tasks: Vec<DownloadTask>,
    pub(crate) download_scroll: ScrollHandle,
    pub(crate) download_attempt: u64,
    pub(crate) scheduler: crate::download_manager::DownloadScheduler,
    pub(crate) downloaded: usize,
    pub(crate) skipped: usize,
    pub(crate) failed: usize,
    pub(crate) smooth_target: Option<(&'static str, SmoothTarget)>,
    pub(crate) smooth_pending: Pixels,
    pub(crate) smooth_animating: bool,
    pub(crate) smooth_scroll_task: Option<Task<()>>,
}

impl AppState {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = AppConfig::load();
        let credentials = crate::config::Credentials::load();
        let username = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("学号")
                .default_value(credentials.username.clone())
        });
        let password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码")
                .masked(true)
                .default_value(credentials.password.clone())
        });
        let cookie_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("粘贴 Cookie：name=value; name2=value2")
        });
        let download_dir_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("下载目录")
                .default_value(config.download_dir.clone())
        });
        let ffmpeg_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空自动")
                .default_value(config.ffmpeg.clone())
        });
        let catalog_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索课程、老师或院系")
        });
        let verification_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入验证码")
        });
        let (download_tx, download_rx) = std::sync::mpsc::channel::<DownloadEvent>();
        let scheduler = crate::download_manager::DownloadScheduler::new(download_tx);

        let app = Self {
            http: None,
            config,
            tab: Tab::Courses,
            nav_history: Vec::new(),
            nav_index: 0,
            login_mode: LoginMode::Password,
            username,
            password,
            cookie_input,
            download_dir_input,
            ffmpeg_input,
            verification_input,
            pending_login: None,
            captcha_path: None,
            course_scroll: UniformListScrollHandle::new(),
            replay_scroll: UniformListScrollHandle::new(),
            collapsed_terms: HashSet::new(),
            collapsed_sections: HashSet::new(),
            busy: false,
            downloading: false,
            active_downloads: HashSet::new(),
            status: "请登录教学网".to_string(),
            error: None,
            courses: Vec::new(),
            selected_course: None,
            replays: Vec::new(),
            course_table: None,
            course_table_key: String::new(),
            replays_loading: false,
            catalog: Vec::new(),
            catalog_term: crate::cli::current_term(),
            catalog_loaded: false,
            catalog_syncing: false,
            catalog_synced_at: 0,
            catalog_search,
            catalog_scroll: UniformListScrollHandle::new(),
            catalog_open: None,
            catalog_replays: Vec::new(),
            catalog_replays_loading: false,
            catalog_kind: crate::ui_catalog::StudentKind::All,
            catalog_college: String::new(),
            catalog_only_recorded: true,
            catalog_term_select: None,
            catalog_college_select: None,
            catalog_progress: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            catalog_snapshot: Default::default(),
            replays_loading_label: "正在加载回放…".to_string(),
            pending_haoxue_course: None,
            selected_replays: HashSet::new(),
            dir_cache: Default::default(),
            update_info: None,
            update_dismissed: false,
            update_busy: false,
            update_error: None,
            update_checked: false,
            download_tasks: Vec::new(),
            download_scroll: ScrollHandle::new(),
            download_attempt: 0,
            scheduler,
            downloaded: 0,
            skipped: 0,
            failed: 0,
            smooth_target: None,
            smooth_pending: px(0.0),
            smooth_animating: false,
            smooth_scroll_task: None,
        };
        cx.subscribe_in(
            &app.catalog_search,
            window,
            |this, _input, event: &gpui_component::input::InputEvent, _window, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.catalog_scroll = UniformListScrollHandle::new();
                    cx.notify();
                }
            },
        )
        .detach();
        // Apply every queued download event in one update and repaint once:
        // with dozens of segment workers reporting progress, handling events
        // one by one repainted the window hundreds of times a second.
        cx.spawn_in(window, async move |this, cx| loop {
            let mut batch = Vec::new();
            let mut disconnected = false;
            loop {
                match download_rx.try_recv() {
                    Ok(event) => batch.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                let _ = this.update_in(cx, |this, _window, cx| {
                    for event in batch {
                        this.on_download_event(event);
                    }
                    cx.notify();
                });
            }
            if disconnected {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
        })
        .detach();
        app
    }

    pub(crate) fn bootstrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_session(window, cx);
        #[cfg(not(debug_assertions))]
        if self.config.auto_update {
            self.check_updates(false, cx);
        }
    }

    #[cfg(not(debug_assertions))]
    pub(crate) fn check_updates(&mut self, force: bool, cx: &mut Context<Self>) {
        if force {
            self.update_checked = false;
            self.update_dismissed = false;
            self.update_info = None;
            self.update_error = None;
        }
        if self.update_checked {
            return;
        }
        self.update_checked = true;
        let current = env!("CARGO_PKG_VERSION").to_string();
        self.run_background(
            cx,
            move || crate::update::check(&current),
            move |this, result, cx| match result {
                Ok(Some(info)) => {
                    this.update_info = Some(info);
                    this.update_dismissed = false;
                    this.update_error = None;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_secs(30))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            if this.update_info.is_some()
                                && !this.update_dismissed
                                && !this.update_busy
                            {
                                this.update_dismissed = true;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                Ok(None) if force => {
                    this.status = format!("已是最新版本 v{}", env!("CARGO_PKG_VERSION"));
                    cx.notify();
                }
                Err(error) if force => {
                    this.update_error = Some(format!("检查更新失败：{error:#}"));
                    cx.notify();
                }
                _ => {}
            },
        );
    }

    pub(crate) fn start_update(&mut self, cx: &mut Context<Self>) {
        if self.update_busy {
            return;
        }
        #[cfg(not(debug_assertions))]
        {
            self.update_busy = true;
            self.update_error = None;
            self.status = "正在下载更新…".to_string();
            cx.notify();
            self.run_background(
                cx,
                crate::update::perform_update,
                |this, result, cx| {
                    this.update_busy = false;
                    match result {
                        Ok(version) => {
                            this.status = format!("已更新到 v{version}，正在重启…");
                            cx.notify();
                            let error = self_update::restart::restart().unwrap_err();
                            this.update_error =
                                Some(format!("更新完成，但重启失败：{error:#}"));
                            this.status = "更新完成，请手动重启应用".to_string();
                            cx.notify();
                        }
                        Err(error) => {
                            this.update_error = Some(format!("更新失败：{error:#}"));
                            this.status = "更新失败".to_string();
                            cx.notify();
                        }
                    }
                },
            );
        }
        #[cfg(debug_assertions)]
        {
            self.update_error = Some("开发构建不执行自动更新".to_string());
            cx.notify();
        }
    }

    pub(crate) fn manual_check_updates(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(debug_assertions))]
        {
            self.check_updates(true, cx);
        }
        #[cfg(debug_assertions)]
        {
            self.update_error = Some("开发构建不检查更新".to_string());
            cx.notify();
        }
    }

    pub(crate) fn toggle_auto_update(&mut self, cx: &mut Context<Self>) {
        self.config.auto_update = !self.config.auto_update;
        match self.config.save() {
            Ok(()) => {
                self.status = if self.config.auto_update {
                    "已开启自动更新".to_string()
                } else {
                    "已关闭自动更新".to_string()
                };
            }
            Err(error) => {
                self.error = Some(format!("保存设置失败：{error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        self.update_dismissed = true;
        cx.notify();
    }

    pub(crate) fn run_blocking<T, F, A>(&mut self, window: &mut Window, cx: &mut Context<Self>, work: F, apply: A)
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        A: FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(work());
        });
        cx.spawn_in(window, async move |this, cx| loop {
            match rx.try_recv() {
                Ok(value) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        apply(this, value, window, cx);
                        cx.notify();
                    });
                    break;
                }
                Err(TryRecvError::Empty) => {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                }
                Err(TryRecvError::Disconnected) => break,
            }
        })
        .detach();
    }

    #[cfg_attr(debug_assertions, allow(dead_code))]
    fn run_background<T, F, A>(&mut self, cx: &mut Context<Self>, work: F, apply: A)
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        A: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(work());
        });
        cx.spawn(async move |this, cx| loop {
            match rx.try_recv() {
                Ok(value) => {
                    let _ = this.update(cx, |this, cx| {
                        apply(this, value, cx);
                        cx.notify();
                    });
                    break;
                }
                Err(TryRecvError::Empty) => {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                }
                Err(TryRecvError::Disconnected) => break,
            }
        })
        .detach();
    }

    fn restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let http = match Http::new(AppConfig::cookie_path()) {
            Ok(http) => http,
            Err(error) => {
                self.error = Some(format!("初始化 Cookie 存储失败：{error:#}"));
                return;
            }
        };
        if http.cookie_count() == 0 {
            return;
        }
        self.status = "检查已保存的登录状态…".to_string();
        self.busy = true;
        let probe = http.clone();
        self.run_blocking(
            window,
            cx,
            move || auth::validate_blackboard(&probe),
            |this, valid, window, cx| {
                this.busy = false;
                if valid {
                    this.http = Some(http);
                    this.status = "已恢复登录状态".to_string();
                    this.load_courses(window, cx);
                } else {
                    let username = this.username.read(cx).value().trim().to_string();
                    let password = this.password.read(cx).value().to_string();
                    if !username.is_empty() && !password.is_empty() {
                        this.status = "登录状态已失效，正在自动重新登录…".to_string();
                        this.error = None;
                        this.start_login(window, cx);
                    } else {
                        this.status = "已保存的 Cookie 已失效，请重新登录".to_string();
                    }
                }
            },
        );
    }

    fn remember_credentials(&self, cx: &Context<Self>) {
        let username = self.username.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        if !username.is_empty() && !password.is_empty() {
            let _ = crate::config::Credentials { username, password }.save();
        }
    }

    pub(crate) fn start_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let username = self.username.read(cx).value().to_string();
        let password = self.password.read(cx).value().to_string();
        if username.trim().is_empty() || password.is_empty() {
            self.error = Some("请输入学号和密码".to_string());
            cx.notify();
            return;
        }
        let cookie_path = AppConfig::cookie_path();
        self.busy = true;
        self.error = None;
        self.status = "正在登录 IAAA / 教学网…".to_string();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            move || auth::begin_login(&username, &password, cookie_path),
            |this, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(auth::LoginOutcome::Success(http)) => {
                        this.http = Some(http);
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.remember_credentials(cx);
                        this.status = "登录成功".to_string();
                        this.load_courses(window, cx);
                    }
                    Ok(auth::LoginOutcome::Verification(pending)) => {
                        this.pending_login = Some(pending);
                        this.captcha_path = None;
                        this.error = None;
                        this.after_pending_login(window, cx);
                    }
                    Ok(auth::LoginOutcome::Failed(message)) => {
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.error = Some(message);
                        this.status = "登录失败".to_string();
                    }
                    Err(error) => {
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.error = Some(format!("{error:#}"));
                        this.status = "登录失败".to_string();
                    }
                }
            },
        );
    }

    fn after_pending_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_login.clone() else {
            return;
        };
        let kind = pending.challenge.kind.clone();
        let placeholder = kind.placeholder();
        self.verification_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        self.status = format!("需要{}：{}", kind.label(), pending.challenge.message);
        self.error = None;
        if kind == auth::VerificationKind::Captcha {
            self.fetch_captcha(window, cx);
        }
        cx.notify();
    }

    fn fetch_captcha(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_login.clone() else {
            return;
        };
        if let Some(old) = self.captcha_path.take() {
            let _ = std::fs::remove_file(old);
        }
        let path = AppConfig::data_dir().join(format!(
            "captcha-{}.jpg",
            chrono::Utc::now().timestamp_millis()
        ));
        self.run_blocking(
            window,
            cx,
            move || auth::fetch_captcha(&pending, &path).map(|_| path),
            |this, result, _window, cx| {
                match result {
                    Ok(path) => this.captcha_path = Some(path),
                    Err(error) => {
                        this.error = Some(format!("获取图形验证码失败：{error:#}"));
                    }
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn submit_verification(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let code = self.verification_input.read(cx).value().trim().to_string();
        if code.is_empty() {
            self.error = Some("请输入验证码".to_string());
            cx.notify();
            return;
        }
        let Some(pending) = self.pending_login.take() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.status = "提交验证码…".to_string();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            move || auth::resume_login(pending, code),
            |this, result, window, cx| {
                this.busy = false;
                this.verification_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                match result {
                    Ok(auth::LoginOutcome::Success(http)) => {
                        this.http = Some(http);
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.remember_credentials(cx);
                        if let Some(course) = this.pending_haoxue_course.take() {
                            this.status = "好学登录成功，正在查询回放…".to_string();
                            this.start_haoxue_fallback(course, window, cx);
                        } else {
                            this.status = "登录成功".to_string();
                            this.load_courses(window, cx);
                        }
                    }
                    Ok(auth::LoginOutcome::Verification(pending)) => {
                        this.pending_login = Some(pending);
                        this.after_pending_login(window, cx);
                    }
                    Ok(auth::LoginOutcome::Failed(message)) => {
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.error = Some(message);
                        this.status = "验证失败".to_string();
                    }
                    Err(error) => {
                        this.pending_login = None;
                        this.captcha_path = None;
                        this.error = Some(format!("{error:#}"));
                        this.status = "验证失败".to_string();
                    }
                }
            },
        );
    }

    pub(crate) fn cancel_verification(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_login = None;
        let was_haoxue = self.pending_haoxue_course.take().is_some();
        if let Some(path) = self.captcha_path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.verification_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.error = None;
        self.status = if was_haoxue {
            "已取消好学登录".to_string()
        } else {
            "已取消二次验证".to_string()
        };
        cx.notify();
    }

    pub(crate) fn refresh_captcha(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fetch_captcha(window, cx);
    }

    pub(crate) fn send_sms_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(pending) = self.pending_login.clone() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.status = "正在发送短信验证码…".to_string();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            move || auth::send_sms_code(&pending),
            |this, result, _window, cx| {
                this.busy = false;
                match result {
                    Ok(mask) => this.status = format!("验证码已发送至 {mask}"),
                    Err(error) => this.error = Some(format!("发送短信验证码失败：{error:#}")),
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn start_cookie_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let cookies = self.cookie_input.read(cx).value().to_string();
        if cookies.trim().is_empty() {
            self.error = Some("请粘贴教学网 Cookie".to_string());
            cx.notify();
            return;
        }
        let cookie_path = AppConfig::cookie_path();
        self.busy = true;
        self.error = None;
        self.status = "正在验证 Cookie…".to_string();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            move || auth::login_with_cookie(&cookies, cookie_path),
            |this, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(http) => {
                        this.http = Some(http);
                        this.status = "Cookie 登录成功".to_string();
                        this.load_courses(window, cx);
                    }
                    Err(error) => {
                        this.error = Some(format!("{error:#}"));
                        this.status = "Cookie 无效".to_string();
                    }
                }
            },
        );
    }

    pub(crate) fn logout(&mut self, cx: &mut Context<Self>) {
        crate::config::Credentials::clear();
        self.reset_session();
        self.status = "已退出登录".to_string();
        cx.notify();
    }

    /// Throw away the school session (cookies, loaded courses) but keep the
    /// saved account, then log in again with it. For when the session has
    /// expired and the automatic re-login cannot recover.
    pub(crate) fn relogin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.reset_session();
        self.status = "正在重新登录…".to_string();
        self.start_login(window, cx);
    }

    fn reset_session(&mut self) {
        match &self.http {
            Some(http) => {
                let _ = http.clear_cookies();
            }
            None => {
                if let Ok(http) = Http::new(AppConfig::cookie_path()) {
                    let _ = http.clear_cookies();
                }
            }
        }
        self.http = None;
        self.courses.clear();
        self.replays.clear();
        self.selected_course = None;
        self.collapsed_terms.clear();
        self.collapsed_sections.clear();
        self.nav_history.clear();
        self.nav_index = 0;
        self.smooth_target = None;
        self.smooth_pending = px(0.0);
        self.pending_login = None;
        self.pending_haoxue_course = None;
        self.captcha_path = None;
        self.replays_loading = false;
        self.replays_loading_label = "正在加载回放…".to_string();
        self.error = None;
    }

    fn load_courses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(http) = self.http.clone() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.status = "加载课程列表…".to_string();
        cx.notify();
        self.run_blocking(
            window,
            cx,
            move || blackboard::list_courses(&http),
            |this, result, window, cx| {
                this.busy = false;
                match result {
                    Ok(courses) => {
                        this.courses = courses;
                        this.status = format!("共 {} 门课程", this.visible_course_count());
                        let first = this.first_visible_course();
                        if let Some(index) = first {
                            let course = this.courses[index].clone();
                            this.selected_course = Some(index);
                            this.load_replays_for(course, window, cx);
                        } else {
                            this.selected_course = None;
                        }
                    }
                    Err(error) => {
                        this.error = Some(format!("{error:#}"));
                        this.status = "课程加载失败".to_string();
                    }
                }
            },
        );
    }

    pub(crate) fn select_course(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_to(
            NavState {
                tab: Tab::Courses,
                selected_course: Some(index),
                catalog_open: None,
            },
            window,
            cx,
        );
    }

    fn show_course(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(course) = self.courses.get(index).cloned() else {
            return;
        };
        self.selected_course = Some(index);
        self.selected_replays.clear();
        self.replay_scroll = UniformListScrollHandle::new();
        self.load_replays_for(course, window, cx);
        cx.notify();
    }

    fn replay_cache_path(course: &Course) -> PathBuf {
        AppConfig::data_dir()
            .join("replay-cache")
            .join(format!("{}.json", media::sanitize_filename(&course.id)))
    }

    fn load_replay_cache(course: &Course) -> Vec<Replay> {
        let path = Self::replay_cache_path(course);
        fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Replay>>(&text).ok())
            .map(|mut replays| {
                blackboard::sort_replays(&mut replays);
                replays
            })
            .unwrap_or_default()
    }

    fn save_replay_cache(course: &Course, replays: &[Replay]) {
        let path = Self::replay_cache_path(course);
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(data) = serde_json::to_vec_pretty(replays) else {
            return;
        };
        let temporary = path.with_extension("json.tmp");
        if fs::write(&temporary, data).is_ok() {
            let _ = crate::media::replace_file(&temporary, &path);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
        }
    }

    fn merge_replays(cached: Vec<Replay>, fresh: Vec<Replay>) -> Vec<Replay> {
        let mut by_identity: HashMap<String, Replay> = cached
            .into_iter()
            .map(|replay| (replay.identity(), replay))
            .collect();
        let mut merged = Vec::with_capacity(fresh.len());
        for mut replay in fresh {
            if let Some(old) = by_identity.remove(&replay.identity()) {
                if replay.media.is_empty() {
                    replay.media = old.media;
                }
                if replay.guid.is_empty() {
                    replay.guid = old.guid;
                }
                if replay.record_time.is_empty() {
                    replay.record_time = old.record_time;
                }
            }
            merged.push(replay);
        }
        blackboard::sort_replays(&mut merged);
        merged
    }

    fn load_replays_for(&mut self, course: Course, window: &mut Window, cx: &mut Context<Self>) {
        let Some(http) = self.http.clone() else {
            return;
        };
        self.replays = Self::load_replay_cache(&course);
        self.replays_loading = true;
        self.replays_loading_label = "正在加载回放…".to_string();
        self.error = None;
        self.status = format!("加载回放：{}", course.name);
        cx.notify();

        let course_for_load = course.clone();
        let course_for_apply = course.clone();
        self.run_blocking(
            window,
            cx,
            move || blackboard::list_replays(&http, &course_for_load),
            move |this, result, window, cx| {
                let current_id = this
                    .selected_course
                    .and_then(|index| this.courses.get(index))
                    .map(|current| current.id.clone());
                let is_current = current_id.as_deref() == Some(course_for_apply.id.as_str());
                if !is_current {
                    // Cache the result even if the user already switched away.
                    if let Ok(fresh) = result {
                        if !fresh.is_empty() {
                            let cached = Self::load_replay_cache(&course_for_apply);
                            Self::save_replay_cache(
                                &course_for_apply,
                                &Self::merge_replays(cached, fresh),
                            );
                        }
                    }
                    return;
                }
                match result {
                    Ok(fresh) if fresh.is_empty() => {
                        this.start_haoxue_fallback(course_for_apply.clone(), window, cx);
                    }
                    Ok(fresh) => {
                        this.replays_loading = false;
                        let cached = this.replays.clone();
                        this.replays = Self::merge_replays(cached, fresh);
                        Self::save_replay_cache(&course_for_apply, &this.replays);
                        let with_media = this
                            .replays
                            .iter()
                            .filter(|replay| !replay.media.is_empty())
                            .count();
                        this.status = format!(
                            "回放 {} 条，其中 {} 条已解析到媒体地址",
                            this.replays.len(),
                            with_media
                        );
                        cx.notify();
                    }
                    Err(error) => {
                        this.replays_loading = false;
                        this.status = "回放加载失败".to_string();
                        this.error = Some(if this.replays.is_empty() {
                            format!("{error:#}")
                        } else {
                            format!("刷新失败，显示本地缓存：{error:#}")
                        });
                        cx.notify();
                    }
                }
            },
        );
    }

    fn start_haoxue_fallback(
        &mut self,
        course: Course,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(http) = self.http.clone() else {
            return;
        };
        let username = self.username.read(cx).value().trim().to_string();
        let password = self.password.read(cx).value().to_string();
        self.replays_loading = true;
        self.replays_loading_label = "正在查询好学…".to_string();
        self.error = None;
        self.status = "教学网没有解析到回放，正在查询好学…".to_string();
        cx.notify();

        let course_for_load = course.clone();
        let course_for_apply = course.clone();
        self.run_blocking(
            window,
            cx,
            move || -> anyhow::Result<HaoxueFetch> {
                if crate::haoxue::session_valid(&http) {
                    crate::haoxue::normalize_cookies(&http);
                    let replays = crate::haoxue::list_replays(&http, &course_for_load)?;
                    return Ok(HaoxueFetch::Replays { http, replays });
                }
                match auth::begin_haoxue_login(&username, &password, AppConfig::cookie_path())? {
                    auth::LoginOutcome::Success(haoxue_http) => {
                        let replays =
                            crate::haoxue::list_replays(&haoxue_http, &course_for_load)?;
                        Ok(HaoxueFetch::Replays {
                            http: haoxue_http,
                            replays,
                        })
                    }
                    auth::LoginOutcome::Verification(pending) => {
                        Ok(HaoxueFetch::Verification(pending))
                    }
                    auth::LoginOutcome::Failed(message) => Err(anyhow::anyhow!(message)),
                }
            },
            move |this, result, _window, cx| {
                let current_id = this
                    .selected_course
                    .and_then(|index| this.courses.get(index))
                    .map(|current| current.id.clone());
                let is_current = current_id.as_deref() == Some(course_for_apply.id.as_str());
                match result {
                    Ok(HaoxueFetch::Replays { http, replays }) => {
                        this.http = Some(http);
                        if !is_current {
                            let cached = Self::load_replay_cache(&course_for_apply);
                            Self::save_replay_cache(
                                &course_for_apply,
                                &Self::merge_replays(cached, replays),
                            );
                            return;
                        }
                        this.replays_loading = false;
                        let cached = this.replays.clone();
                        this.replays = Self::merge_replays(cached, replays);
                        Self::save_replay_cache(&course_for_apply, &this.replays);
                        this.error = None;
                        this.status = if this.replays.is_empty() {
                            "教学网和好学都没有解析到回放".to_string()
                        } else {
                            format!("好学回放 {} 条", this.replays.len())
                        };
                    }
                    Ok(HaoxueFetch::Verification(pending)) => {
                        if !is_current {
                            return;
                        }
                        this.replays_loading = false;
                        this.pending_login = Some(pending);
                        this.pending_haoxue_course = Some(course_for_apply);
                        this.status = "好学登录需要二次验证".to_string();
                    }
                    Err(error) => {
                        if !is_current {
                            return;
                        }
                        this.replays_loading = false;
                        this.status = "好学查询失败".to_string();
                        this.error = Some(if this.replays.is_empty() {
                            format!("{error:#}")
                        } else {
                            format!("好学查询失败，保留本地缓存：{error:#}")
                        });
                    }
                }
                cx.notify();
            },
        );
    }

    pub(crate) fn refresh_replays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_course {
            self.select_course(index, window, cx);
        }
    }

    fn replay_output_dir(&self, replay: &Replay) -> PathBuf {
        media::course_dir(&self.config.download_path(), &replay.course_name)
    }

    fn dir_listing(&self, dir: &PathBuf) -> std::rc::Rc<Vec<media::DirEntryInfo>> {
        const FRESH_FOR: Duration = Duration::from_millis(1500);
        let mut cache = self.dir_cache.borrow_mut();
        if let Some((read_at, entries)) = cache.get(dir) {
            if read_at.elapsed() < FRESH_FOR {
                return entries.clone();
            }
        }
        let entries = std::rc::Rc::new(media::list_dir(dir));
        cache.insert(dir.clone(), (std::time::Instant::now(), entries.clone()));
        entries
    }

    fn invalidate_dir_cache(&self) {
        self.dir_cache.borrow_mut().clear();
    }

    pub(crate) fn replay_downloaded(&self, replay: &Replay) -> bool {
        let dir = self.replay_output_dir(replay);
        let entries = self.dir_listing(&dir);
        media::find_downloaded_in(&dir, &entries, &replay.sub_title, &replay.lecturer).is_some()
    }

    pub(crate) fn replay_in_progress(&self, replay: &Replay) -> bool {
        self.active_downloads.contains(&replay.identity())
    }

    pub(crate) fn replay_has_cache(&self, replay: &Replay) -> bool {
        let dir = self.replay_output_dir(replay);
        let entries = self.dir_listing(&dir);
        media::find_in_progress_in(&dir, &entries, &replay.sub_title, &replay.lecturer)
    }

    pub(crate) fn download_replay(
        &mut self,
        replay: Replay,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replay_downloaded(&replay) {
            self.status = "该回放已下载，无需重复下载".to_string();
            cx.notify();
            return;
        }
        if self.active_downloads.contains(&replay.identity()) {
            self.status = "该回放正在下载中".to_string();
            cx.notify();
            return;
        }
        self.download_many(vec![replay], window, cx);
    }

    /// Repaint the replay tables: their rows read the selection from here.
    fn notify_tables(&self, cx: &mut Context<Self>) {
        if let Some(table) = &self.course_table {
            table.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub(crate) fn set_replays_selected(
        &mut self,
        ids: Vec<String>,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        for id in ids {
            if selected {
                self.selected_replays.insert(id);
            } else {
                self.selected_replays.remove(&id);
            }
        }
        self.notify_tables(cx);
    }

    /// Download the ticked replays of the current course, skipping ones that
    /// are already downloaded or downloading.
    pub(crate) fn download_selected_replays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending: Vec<Replay> = self
            .current_replays()
            .iter()
            .filter(|replay| self.selected_replays.contains(&replay.identity()))
            .filter(|replay| !self.replay_downloaded(replay) && !self.replay_in_progress(replay))
            .cloned()
            .collect();
        self.selected_replays.clear();
        if pending.is_empty() {
            self.status = "选中的回放都已下载或正在下载".to_string();
            self.notify_tables(cx);
            return;
        }
        self.download_many(pending, window, cx);
        self.notify_tables(cx);
    }

    fn download_many(
        &mut self,
        replays: Vec<Replay>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.downloading {
            let keep_tasks = self.download_tasks.iter().any(|task| {
                matches!(
                    task.state,
                    DownloadTaskState::Paused | DownloadTaskState::Failed
                )
            });
            if !keep_tasks {
                self.download_tasks.clear();
                self.download_scroll = ScrollHandle::new();
                self.downloaded = 0;
                self.skipped = 0;
                self.failed = 0;
            }
        }
        self.enqueue_downloads(replays, cx);
    }

    fn enqueue_downloads(&mut self, replays: Vec<Replay>, cx: &mut Context<Self>) {
        let Some(http) = self.http.clone() else {
            self.error = Some("请先登录".to_string());
            cx.notify();
            return;
        };
        let replays: Vec<Replay> = replays
            .into_iter()
            .filter(|replay| {
                !self.replay_downloaded(replay)
                    && !self.active_downloads.contains(&replay.identity())
            })
            .collect();
        if replays.is_empty() {
            self.status = "没有需要下载的回放（已全部下载或正在下载）".to_string();
            cx.notify();
            return;
        }

        let output = self.config.download_path();
        let ffmpeg = crate::ffmpeg::resolve(&self.config.ffmpeg);
        self.downloading = true;
        self.error = None;
        self.status = format!("已加入下载队列：{} 条", replays.len());
        for replay in replays {
            self.download_attempt += 1;
            let attempt = self.download_attempt;
            let control = DownloadControl::new();
            let id = replay.identity();
            let title = replay.display_title();
            self.active_downloads.insert(id.clone());
            let task = DownloadTask {
                id: id.clone(),
                title,
                state: DownloadTaskState::Queued,
                downloaded: 0,
                total: 0,
                detail: "排队中".to_string(),
                attempt,
                control: Some(control.clone()),
                replay: replay.clone(),
            };
            if let Some(index) = self
                .download_tasks
                .iter()
                .position(|task| task.id == id)
            {
                self.download_tasks[index] = task;
            } else {
                self.download_tasks.push(task);
            }
            self.scheduler.enqueue(
                http.clone(),
                replay,
                output.clone(),
                ffmpeg.clone(),
                attempt,
                control,
            );
        }
        cx.notify();
    }

    fn task_for_attempt(&mut self, id: &str, attempt: u64) -> Option<&mut DownloadTask> {
        self.download_tasks
            .iter_mut()
            .find(|task| task.id == id && task.attempt == attempt)
    }

    fn finish_downloads_if_idle(&mut self) {
        if !self.active_downloads.is_empty() {
            return;
        }
        self.downloading = false;
        if self
            .download_tasks
            .iter()
            .any(|task| task.state == DownloadTaskState::Paused)
        {
            self.status = format!(
                "下载结束：新增 {}，跳过 {}，失败 {}（部分任务已暂停）",
                self.downloaded, self.skipped, self.failed
            );
        } else {
            self.status = format!(
                "下载完成：新增 {}，跳过 {}，失败 {}",
                self.downloaded, self.skipped, self.failed
            );
        }
    }

    pub(crate) fn pause_download(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(task) = self
            .download_tasks
            .iter_mut()
            .find(|task| task.id == id)
        else {
            return;
        };
        if task.state != DownloadTaskState::Downloading {
            return;
        }
        if let Some(control) = &task.control {
            control.pause();
        }
        task.state = DownloadTaskState::Paused;
        task.detail = "已暂停".to_string();
        let title = task.title.clone();
        self.active_downloads.remove(id);
        self.downloading = !self.active_downloads.is_empty();
        self.status = format!("已暂停：{title}");
        cx.notify();
    }

    pub(crate) fn resume_download(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(replay) = self
            .download_tasks
            .iter()
            .find(|task| task.id == id)
            .filter(|task| {
                matches!(
                    task.state,
                    DownloadTaskState::Paused | DownloadTaskState::Failed
                )
            })
            .map(|task| task.replay.clone())
        else {
            return;
        };
        self.enqueue_downloads(vec![replay], cx);
    }

    pub(crate) fn stop_download(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(index) = self
            .download_tasks
            .iter()
            .position(|task| task.id == id)
        else {
            return;
        };
        let task = &self.download_tasks[index];
        if matches!(
            task.state,
            DownloadTaskState::Done | DownloadTaskState::Skipped | DownloadTaskState::Failed
        ) {
            return;
        }
        if let Some(control) = &task.control {
            control.stop();
        }
        let title = task.title.clone();
        self.download_tasks.remove(index);
        self.active_downloads.remove(id);
        self.downloading = !self.active_downloads.is_empty();
        self.status = format!("已停止并移出队列：{title}");
        cx.notify();
    }

    pub(crate) fn download_footer_visible(&self) -> bool {
        self.downloading
            || self.error.is_some()
            || self.download_tasks.iter().any(|task| {
                matches!(
                    task.state,
                    DownloadTaskState::Paused | DownloadTaskState::Failed
                )
            })
    }

    fn on_download_event(&mut self, event: DownloadEvent) {
        if !matches!(event, DownloadEvent::Progress { .. }) {
            // A replay finished, paused or failed: its files changed on disk.
            self.invalidate_dir_cache();
        }
        match event {
            DownloadEvent::Progress {
                attempt,
                id,
                title,
                downloaded,
                total,
                detail,
                merging,
            } => {
                let paused = match self.task_for_attempt(&id, attempt) {
                    Some(task) => match task.state {
                        DownloadTaskState::Paused => {
                            task.downloaded = downloaded;
                            task.total = total;
                            task.detail = detail.clone();
                            true
                        }
                        DownloadTaskState::Done
                        | DownloadTaskState::Skipped
                        | DownloadTaskState::Failed => return,
                        _ => {
                            task.state = if merging {
                                DownloadTaskState::Merging
                            } else {
                                DownloadTaskState::Downloading
                            };
                            task.downloaded = downloaded;
                            task.total = total;
                            task.detail = detail.clone();
                            false
                        }
                    },
                    None => return,
                };
                if !paused {
                    self.status = format!("{title}：{detail}");
                }
            }
            DownloadEvent::Done {
                attempt,
                id,
                title,
                path,
                skipped,
            } => {
                if self.task_for_attempt(&id, attempt).is_none() {
                    return;
                }
                if let Some(task) = self.task_for_attempt(&id, attempt) {
                    task.state = if skipped {
                        DownloadTaskState::Skipped
                    } else {
                        DownloadTaskState::Done
                    };
                    task.total = task.total.max(task.downloaded);
                    task.downloaded = task.total;
                    task.detail = path.display().to_string();
                }
                self.active_downloads.remove(&id);
                if skipped {
                    self.skipped += 1;
                    self.status = format!("已存在，跳过：{title}");
                } else {
                    self.downloaded += 1;
                    self.status = format!("已保存：{}", path.display());
                }
                self.finish_downloads_if_idle();
            }
            DownloadEvent::Stopped { attempt, id, title } => {
                if self.task_for_attempt(&id, attempt).is_none() {
                    return;
                }
                self.download_tasks.retain(|task| task.id != id);
                self.active_downloads.remove(&id);
                self.downloading = !self.active_downloads.is_empty();
                self.status = format!("已停止并移出队列：{title}");
            }
            DownloadEvent::Paused { attempt, id, title } => {
                if self.task_for_attempt(&id, attempt).is_none() {
                    return;
                }
                if let Some(task) = self.task_for_attempt(&id, attempt) {
                    task.state = DownloadTaskState::Paused;
                    task.detail = "已暂停".to_string();
                }
                self.active_downloads.remove(&id);
                self.downloading = !self.active_downloads.is_empty();
                self.status = format!("已暂停：{title}");
            }
            DownloadEvent::Failed {
                attempt,
                id,
                title,
                error,
            } => {
                if self.task_for_attempt(&id, attempt).is_none() {
                    return;
                }
                if let Some(task) = self.task_for_attempt(&id, attempt) {
                    task.state = DownloadTaskState::Failed;
                    task.detail = error.clone();
                }
                self.active_downloads.remove(&id);
                self.failed += 1;
                self.error = Some(format!("{title}：{error}"));
                self.status = format!("失败：{title}");
                self.finish_downloads_if_idle();
            }
        }
    }

    pub(crate) fn toggle_sidebar_section(
        &mut self,
        section: SidebarSection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = match section {
            SidebarSection::Courses => "courses",
        };
        if !self.collapsed_sections.remove(key) {
            self.collapsed_sections.insert(key.to_string());
        }
        cx.notify();
    }

    fn current_nav(&self) -> NavState {
        NavState {
            tab: self.tab,
            selected_course: self.selected_course,
            catalog_open: self.catalog_open.clone(),
        }
    }

    pub(crate) fn navigate_to(&mut self, next: NavState, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.current_nav();
        if next == current {
            return;
        }
        if self.nav_history.is_empty() {
            self.nav_history.push(current);
            self.nav_index = 0;
        }
        self.nav_history.truncate(self.nav_index + 1);
        self.nav_history.push(next.clone());
        self.nav_index = self.nav_history.len() - 1;
        self.apply_nav(next, window, cx);
    }

    pub(crate) fn can_go_back(&self) -> bool {
        self.nav_index > 0
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        !self.nav_history.is_empty() && self.nav_index + 1 < self.nav_history.len()
    }

    pub(crate) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_go_back() {
            return;
        }
        self.nav_index -= 1;
        let state = self.nav_history[self.nav_index].clone();
        self.apply_nav(state, window, cx);
    }

    pub(crate) fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_go_forward() {
            return;
        }
        self.nav_index += 1;
        let state = self.nav_history[self.nav_index].clone();
        self.apply_nav(state, window, cx);
    }

    fn apply_nav(&mut self, state: NavState, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = state.tab;
        match state.tab {
            Tab::Courses => {
                if let Some(index) = state.selected_course {
                    if self.selected_course != Some(index) {
                        self.show_course(index, window, cx);
                    }
                }
            }
            Tab::AllCourses => match state.catalog_open {
                Some(key) => {
                    if self.catalog_open.as_deref() != Some(key.as_str()) {
                        self.open_catalog_course(key, window, cx);
                    }
                }
                None => {
                    self.catalog_open = None;
                    if !self.catalog_loaded {
                        self.load_catalog(window, cx);
                    }
                }
            },
            Tab::Settings => {}
        }
        cx.notify();
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_to(
            NavState {
                tab: Tab::Settings,
                selected_course: self.selected_course,
                catalog_open: self.catalog_open.clone(),
            },
            window,
            cx,
        );
    }

    pub(crate) fn set_theme(&mut self, mode: crate::theme::ThemeMode, cx: &mut Context<Self>) {
        self.config.theme = mode.pref().to_string();
        let _ = self.config.save();
        crate::theme::apply(mode.pref(), cx);
        cx.notify();
    }

    /// A course is hidden if its key or its exact name was marked
    /// "不感兴趣".
    pub(crate) fn is_course_hidden(&self, key: &str, name: &str) -> bool {
        self.config.is_course_hidden(key, name)
    }

    pub(crate) fn hide_course(&mut self, key: String, name: String, cx: &mut Context<Self>) {
        if !self.is_course_hidden(&key, &name) {
            self.config.hidden_courses.push(crate::config::HiddenCourse {
                key,
                name: name.trim().to_string(),
            });
            let _ = self.config.save();
        }
        if let Some(course) = self.selected_course().cloned() {
            if self.is_course_hidden(&course.key(), &course.name) {
                self.selected_course = None;
                self.replays.clear();
            }
        }
        if let Some(open) = self.catalog_open.clone() {
            let name = self
                .catalog
                .iter()
                .find(|course| course.key == open)
                .map(|course| course.title.clone())
                .unwrap_or_default();
            if self.is_course_hidden(&open, &name) {
                self.catalog_open = None;
                self.catalog_replays.clear();
            }
        }
        self.error = None;
        self.status = format!(
            "已隐藏《{}》，可在设置里恢复 · 剩余 {} 门课程",
            name.trim(),
            self.visible_course_count()
        );
        cx.notify();
    }

    /// The top course in the sidebar (newest term first), skipping hidden ones.
    pub(crate) fn first_visible_course(&self) -> Option<usize> {
        self.sidebar_rows()
            .into_iter()
            .find_map(|row| match row {
                crate::ui_courses::SidebarRow::Enrolled(index) => Some(index),
                _ => None,
            })
            .or_else(|| {
                self.courses
                    .iter()
                    .position(|course| !self.is_course_hidden(&course.key(), &course.name))
            })
    }

    /// Enrolled courses left after removing the ones marked 不感兴趣.
    pub(crate) fn visible_course_count(&self) -> usize {
        self.courses
            .iter()
            .filter(|course| !self.is_course_hidden(&course.key(), &course.name))
            .count()
    }

    pub(crate) fn unhide_course(&mut self, key: &str, cx: &mut Context<Self>) {
        self.config.hidden_courses.retain(|hidden| hidden.key != key);
        let _ = self.config.save();
        self.status = format!(
            "已恢复 · 共 {} 门课程",
            self.visible_course_count()
        );
        cx.notify();
    }

    pub(crate) fn toggle_term(&mut self, term: String, cx: &mut Context<Self>) {
        if !self.collapsed_terms.remove(&term) {
            self.collapsed_terms.insert(term);
        }
        cx.notify();
    }

    pub(crate) fn save_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let download_dir = self.download_dir_input.read(cx).value().trim().to_string();
        let ffmpeg = self.ffmpeg_input.read(cx).value().trim().to_string();
        self.config.download_dir = download_dir;
        self.config.ffmpeg = ffmpeg;
        match self.config.save() {
            Ok(()) => {
                self.status = "设置已保存".to_string();
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("保存设置失败：{error:#}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn selected_course(&self) -> Option<&Course> {
        self.selected_course.and_then(|index| self.courses.get(index))
    }
}
