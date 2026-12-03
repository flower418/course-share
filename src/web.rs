//! Local Web GUI demo for the onlineroomse "all courses" chain.
//!
//! Run:
//!   course-share web [--port 8765] [--term 26-27-1] [--no-open]
//!
//! The server loads a cached catalog, refreshes course metadata for the term,
//! then builds course -> replay mappings in the background. The browser page
//! supports search, course/replay browsing and downloads.

use crate::blackboard::Replay;
use crate::cli;
use crate::config::AppConfig;
use crate::download::{self, DownloadControl, DownloadEvent, MergeOutcome, Prepared};
use crate::ffmpeg;
use crate::http::Http;
use crate::media::MediaCandidate;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};
use url::Url;

const INDEX_HTML: &str = include_str!("web/index.html");
const MAX_SEARCH_RESULTS: usize = 300;
const MAX_ACTIVE_DOWNLOADS: usize = 2;
const SESSION_TTL_SECS: i64 = 6 * 3600;

#[derive(Clone, Serialize, Deserialize, Default)]
struct CachedSession {
    sub_id: String,
    title: String,
    begin: String,
    begin_unix: i64,
    duration_secs: i64,
    guid: String,
    media: Vec<MediaCandidate>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct CachedCourse {
    id: String,
    title: String,
    teacher: String,
    room: String,
    college: String,
    term: String,
    kcdm: String,
    #[serde(default)]
    student_type: String,
    #[serde(default)]
    sessions: Vec<CachedSession>,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    sessions_updated_at: i64,
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct CacheFile {
    term: String,
    updated_at: i64,
    courses: Vec<CachedCourse>,
}

#[derive(Clone, Serialize)]
struct SyncStatus {
    term: String,
    syncing: bool,
    phase: String,
    days_done: usize,
    days_total: usize,
    courses: usize,
    mapped: usize,
    map_done: usize,
    map_total: usize,
    error: Option<String>,
    last_sync: Option<String>,
}

#[derive(Clone, Serialize)]
struct DownloadJob {
    id: String,
    course: String,
    title: String,
    state: String,
    downloaded: u64,
    total: u64,
    detail: String,
    path: String,
    error: String,
}

struct WebState {
    http: Http,
    full_map: bool,
    courses: Mutex<Vec<CachedCourse>>,
    status: Mutex<SyncStatus>,
    downloads: Mutex<Vec<DownloadJob>>,
}

type Shared = Arc<WebState>;

struct Options {
    port: u16,
    term: String,
    open_browser: bool,
    full_map: bool,
}

pub fn is_web() -> bool {
    std::env::args().nth(1).as_deref() == Some("web")
}

pub fn run() -> Result<()> {
    let options = Options::parse()?;
    let http = Http::new(AppConfig::cookie_path()).context("初始化 Cookie 存储")?;
    if http.cookie_value("_token").is_none() {
        eprintln!(
            "警告：cookies.json 中没有 _token。请先在桌面应用里打开任意一条回放，\
             或使用 probe 登录一次，否则媒体 key 会 401。"
        );
    }

    let state = Arc::new(WebState {
        http,
        full_map: options.full_map,
        courses: Mutex::new(Vec::new()),
        status: Mutex::new(SyncStatus {
            term: options.term.clone(),
            syncing: false,
            phase: "启动".to_string(),
            days_done: 0,
            days_total: 0,
            courses: 0,
            mapped: 0,
            map_done: 0,
            map_total: 0,
            error: None,
            last_sync: None,
        }),
        downloads: Mutex::new(Vec::new()),
    });

    let cached = load_cache(&options.term);
    if !cached.is_empty() {
        let mapped = cached
            .iter()
            .filter(|course| !course.sessions.is_empty())
            .count();
        let count = cached.len();
        if let Ok(mut courses) = state.courses.lock() {
            *courses = cached;
        }
        if let Ok(mut status) = state.status.lock() {
            status.courses = count;
            status.mapped = mapped;
            status.last_sync = Some("本地缓存".to_string());
            status.phase = "已加载缓存，准备刷新".to_string();
        }
        println!("已加载缓存：{count} 门课，{mapped} 门已有回放映射");
    }

    start_sync(state.clone(), options.term.clone());

    let bind = format!("127.0.0.1:{}", options.port);
    let server = Server::http(&bind).map_err(|error| anyhow!("绑定 {bind} 失败: {error}"))?;
    let addr = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| anyhow!("无法获取监听地址"))?;
    let url = format!("http://127.0.0.1:{}", addr.port());
    println!("Course Share Web GUI: {url}");
    println!("按 Ctrl-C 停止。");
    if options.open_browser {
        if let Err(error) = crate::preview::open_browser(&url) {
            eprintln!("打开浏览器失败：{error:#}；请手动访问 {url}");
        }
    }

    for request in server.incoming_requests() {
        let state = state.clone();
        thread::spawn(move || handle(request, state));
    }
    Ok(())
}

impl Options {
    fn parse() -> Result<Self> {
        let mut port = 8765u16;
        let mut term = cli::current_term();
        let mut open_browser = true;
        let mut full_map = true;
        let mut args = std::env::args().skip(2);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--port" => {
                    port = args
                        .next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(8765);
                }
                "--term" | "-t" => {
                    if let Some(value) = args.next() {
                        term = value;
                    }
                }
                "--no-open" => open_browser = false,
                "--full-map" => full_map = true,
                "--lazy" => full_map = false,
                "--help" | "-h" => {
                    println!(
                        "course-share web [--port 8765] [--term 26-27-1] [--no-open] [--lazy]\n\
                         启动本地 Web GUI；默认自动打开浏览器。\n\
                         默认后台建立全部课程的回放映射；--lazy 只建前 120 门，其余按需。"
                    );
                    std::process::exit(0);
                }
                other => bail!("未知参数 {other}"),
            }
        }
        Ok(Self {
            port,
            term,
            open_browser,
            full_map,
        })
    }
}

fn start_sync(state: Shared, term: String) {
    {
        let Ok(mut status) = state.status.lock() else {
            return;
        };
        if status.syncing {
            return;
        }
        status.syncing = true;
        status.term = term.clone();
        status.phase = "准备同步".to_string();
        status.error = None;
        status.days_done = 0;
        status.days_total = 0;
        status.map_done = 0;
        status.map_total = 0;
    }
    thread::spawn(move || {
        let result = sync_catalog(&state, &term);
        if let Ok(mut status) = state.status.lock() {
            status.syncing = false;
            match result {
                Ok(()) => {
                    status.phase = if state.full_map {
                        "完成".to_string()
                    } else {
                        "按需加载".to_string()
                    };
                    status.last_sync = Some(Local::now().format("%m-%d %H:%M:%S").to_string());
                }
                Err(error) => {
                    status.phase = "失败".to_string();
                    status.error = Some(format!("{error:#}"));
                }
            }
        }
    });
}

fn sync_catalog(state: &Shared, term: &str) -> Result<()> {
    let (start, end) = term_dates(term);
    let today = Local::now().date_naive();
    let end = end.min(today);
    if start > end {
        bail!("学期 {term} 还没有开始（{start} > {end}）");
    }

    let mut dates = Vec::new();
    let mut date = start;
    while date <= end && dates.len() < 160 {
        dates.push(date);
        date += ChronoDuration::days(1);
    }

    {
        let mut status = state.status.lock().map_err(|_| anyhow!("status lock"))?;
        status.days_total = dates.len();
        status.phase = "同步课程目录".to_string();
    }

    let cached = load_cache(term);
    let mut map: HashMap<String, CachedCourse> = cached
        .into_iter()
        .map(|course| (course.id.clone(), course))
        .collect();

    let mut failures = 0usize;
    for (index, date) in dates.iter().enumerate() {
        let text = date.format("%Y-%m-%d").to_string();
        match cli::fetch_day_courses(&state.http, &text) {
            Ok(items) => {
                failures = 0;
                for item in items {
                    let id = cli::field(&item, "id");
                    if id.is_empty() {
                        continue;
                    }
                    let entry = map.entry(id.clone()).or_insert_with(|| CachedCourse {
                        id: id.clone(),
                        ..Default::default()
                    });
                    let title = cli::field(&item, "title");
                    let teacher = {
                        let name = cli::field(&item, "lecturer_name");
                        if name.is_empty() {
                            cli::field(&item, "realname")
                        } else {
                            name
                        }
                    };
                    let room = cli::field(&item, "room_name");
                    let college = cli::field(&item, "structure_name");
                    if !title.is_empty() {
                        entry.title = title;
                    }
                    if !teacher.is_empty() {
                        entry.teacher = teacher;
                    }
                    if !room.is_empty() {
                        entry.room = room;
                    }
                    if !college.is_empty() {
                        entry.college = college;
                    }
                    let info = parse_info(&item);
                    let info_term = format_term(&info);
                    if !info_term.is_empty() {
                        entry.term = info_term;
                    }
                    let kcdm = cli::field(&info, "kcdm");
                    if !kcdm.is_empty() {
                        entry.kcdm = kcdm;
                    }
                    let student_type = cli::field(&item, "course_student_type");
                    if !student_type.is_empty() {
                        entry.student_type = student_type;
                    }
                    entry.updated_at = now_secs();
                }
            }
            Err(error) => {
                failures += 1;
                if let Ok(mut status) = state.status.lock() {
                    status.error = Some(format!("{text}: {error:#}"));
                }
                if failures >= 5 {
                    bail!("连续 5 天同步失败：{error:#}");
                }
            }
        }

        {
            let mut status = state.status.lock().map_err(|_| anyhow!("status lock"))?;
            status.days_done = index + 1;
            status.courses = map.len();
            status.mapped = map
                .values()
                .filter(|course| !course.sessions.is_empty())
                .count();
        }

        let mut snapshot: Vec<CachedCourse> = map.values().cloned().collect();
        snapshot.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
        if let Ok(mut state_courses) = state.courses.lock() {
            *state_courses = snapshot.clone();
        }
        if index % 10 == 9 {
            let _ = save_cache(term, &snapshot);
        }
        thread::sleep(Duration::from_millis(120));
    }

    let mut courses: Vec<CachedCourse> = map.into_values().collect();
    courses.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
    if let Ok(mut state_courses) = state.courses.lock() {
        *state_courses = courses.clone();
    }
    if let Ok(mut status) = state.status.lock() {
        status.courses = courses.len();
        status.mapped = courses
            .iter()
            .filter(|course| !course.sessions.is_empty())
            .count();
        status.phase = "建立回放映射".to_string();
    }
    let _ = save_cache(term, &courses);

    let now = now_secs();
    let mut ids: Vec<String> = courses
        .iter()
        .filter(|course| {
            course.sessions.is_empty() || now - course.sessions_updated_at > SESSION_TTL_SECS
        })
        .map(|course| course.id.clone())
        .collect();
    if !state.full_map {
        ids.truncate(120);
    }

    if ids.is_empty() {
        return Ok(());
    }

    if let Ok(mut status) = state.status.lock() {
        status.map_total = ids.len();
        status.map_done = 0;
    }

    let next = AtomicUsize::new(0);
    let errors = Mutex::new(Vec::<String>::new());
    thread::scope(|scope| {
        for _ in 0..20 {
            let state = state.clone();
            let ids = &ids;
            let next = &next;
            let errors = &errors;
            scope.spawn(move || loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= ids.len() {
                    break;
                }
                let id = &ids[index];
                match cli::fetch_course_sessions(&state.http, id) {
                    Ok(items) => {
                        let sessions = sessions_from_items(&items);
                        let mut newly_mapped = false;
                        if let Ok(mut courses) = state.courses.lock() {
                            if let Some(course) = courses.iter_mut().find(|course| &course.id == id) {
                                newly_mapped = course.sessions.is_empty();
                                apply_detail_metadata(course, &items);
                                course.sessions = sessions;
                                course.sessions_updated_at = now_secs();
                            }
                        }
                        if newly_mapped {
                            if let Ok(mut status) = state.status.lock() {
                                status.mapped += 1;
                            }
                        }
                    }
                    Err(error) => {
                        if let Ok(mut errors) = errors.lock() {
                            if errors.len() < 20 {
                                errors.push(format!("{id}: {error:#}"));
                            }
                        }
                    }
                }
                let done = if let Ok(mut status) = state.status.lock() {
                    status.map_done += 1;
                    status.map_done
                } else {
                    0
                };
                if done > 0 && done % 250 == 0 {
                    if let Ok(courses) = state.courses.lock() {
                        let _ = save_cache(term, &courses);
                    }
                }
                thread::sleep(Duration::from_millis(5));
            });
        }
    });

    let courses = state
        .courses
        .lock()
        .map_err(|_| anyhow!("courses lock"))?
        .clone();
    if let Ok(mut status) = state.status.lock() {
        status.mapped = courses
            .iter()
            .filter(|course| !course.sessions.is_empty())
            .count();
        if let Ok(errors) = errors.lock() {
            if !errors.is_empty() {
                status.error = Some(format!("{} 门课回放映射失败，例如：{}", errors.len(), errors[0]));
            }
        }
    }
    let _ = save_cache(term, &courses);
    Ok(())
}

fn sessions_from_items(items: &[Value]) -> Vec<CachedSession> {
    let mut sessions: Vec<CachedSession> = items
        .iter()
        .filter_map(|item| {
            let sub_id = cli::field(item, "sub_id");
            if sub_id.is_empty() {
                return None;
            }
            let begin = cli::field(item, "course_begin");
            let begin_unix = begin.trim().parse::<i64>().unwrap_or(0);
            let end_unix = cli::field(item, "course_over")
                .trim()
                .parse::<i64>()
                .unwrap_or(0);
            Some(CachedSession {
                sub_id,
                title: cli::field(item, "sub_title"),
                begin: crate::onlineroomse::format_timestamp_value(&begin),
                begin_unix,
                duration_secs: end_unix.saturating_sub(begin_unix).max(0),
                guid: cli::field(item, "resource_guid"),
                media: cli::session_media(item),
            })
        })
        .collect();
    sessions.sort_by_key(|session| session.begin_unix);
    sessions
}

fn parse_info(item: &Value) -> Value {
    let raw = cli::field(item, "information");
    serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)
}

fn format_term(info: &Value) -> String {
    let year = cli::field(info, "kkxn");
    let semester = cli::field(info, "kkxq");
    if year.is_empty() || semester.is_empty() {
        String::new()
    } else {
        format!("{year}学年第{semester}学期")
    }
}

fn apply_detail_metadata(course: &mut CachedCourse, items: &[Value]) {
    let Some(item) = items.first() else {
        return;
    };
    let title = cli::field(item, "title");
    if !title.is_empty() {
        course.title = title;
    }
    let teacher = {
        let name = cli::field(item, "lecturer_name");
        if name.is_empty() {
            cli::field(item, "realname")
        } else {
            name
        }
    };
    if !teacher.is_empty() {
        course.teacher = teacher;
    }
    let room = cli::field(item, "room_name");
    if !room.is_empty() {
        course.room = room;
    }
    let college = cli::field(item, "structure_name");
    if !college.is_empty() {
        course.college = college;
    }
    let info = parse_info(item);
    let term = format_term(&info);
    if !term.is_empty() {
        course.term = term;
    }
    let kcdm = cli::field(&info, "kcdm");
    if !kcdm.is_empty() {
        course.kcdm = kcdm;
    }
    let student_type = cli::field(item, "course_student_type");
    if !student_type.is_empty() {
        course.student_type = student_type;
    }
}

fn term_dates(term: &str) -> (NaiveDate, NaiveDate) {
    let date = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).expect("valid term date");
    match term {
        "24-25-1" => (date(2024, 9, 9), date(2025, 1, 12)),
        "24-25-2" => (date(2025, 2, 17), date(2025, 6, 22)),
        "24-25-3" => (date(2025, 6, 23), date(2025, 8, 31)),
        "25-26-1" => (date(2025, 9, 8), date(2026, 1, 11)),
        "25-26-2" => (date(2026, 2, 16), date(2026, 6, 21)),
        "25-26-3" => (date(2026, 6, 22), date(2026, 8, 30)),
        "26-27-1" => (date(2026, 9, 7), date(2027, 1, 10)),
        "26-27-2" => (date(2027, 2, 15), date(2027, 6, 20)),
        _ => current_term_dates(),
    }
}

fn current_term_dates() -> (NaiveDate, NaiveDate) {
    let today = Local::now().date_naive();
    let year = today.year();
    let month = today.month();
    let date = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).expect("valid current term date");
    match month {
        9..=12 => (date(year, 9, 7), date(year + 1, 1, 10)),
        1 => (date(year - 1, 9, 7), date(year, 1, 10)),
        2..=6 => (date(year, 2, 15), date(year, 6, 20)),
        _ => (date(year, 6, 22), date(year, 8, 30)),
    }
}

fn cache_paths(term: &str) -> Vec<PathBuf> {
    let file = format!("web-catalog-{term}.json");
    vec![
        AppConfig::data_dir().join(&file),
        std::env::temp_dir().join("course-share").join(&file),
    ]
}

fn load_cache(term: &str) -> Vec<CachedCourse> {
    for path in cache_paths(term) {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(cache) = serde_json::from_str::<CacheFile>(&text) {
            return cache.courses;
        }
    }
    Vec::new()
}

fn save_cache(term: &str, courses: &[CachedCourse]) -> Result<()> {
    let cache = CacheFile {
        term: term.to_string(),
        updated_at: now_secs(),
        courses: courses.to_vec(),
    };
    let data = serde_json::to_vec(&cache).context("serialize cache")?;
    let mut last_error = None;
    for path in cache_paths(term) {
        let Some(parent) = path.parent() else {
            continue;
        };
        if let Err(error) = fs::create_dir_all(parent) {
            last_error = Some(format!("create {}: {error}", parent.display()));
            continue;
        }
        let temporary = path.with_extension("json.tmp");
        match fs::write(&temporary, &data).and_then(|_| fs::rename(&temporary, &path)) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                last_error = Some(format!("write {}: {error}", path.display()));
            }
        }
    }
    bail!(
        "保存缓存失败：{}",
        last_error.unwrap_or_else(|| "没有可写路径".to_string())
    )
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn handle(mut request: Request, state: Shared) {
    let method = request.method().clone();
    let url = match Url::parse(&format!("http://localhost{}", request.url())) {
        Ok(url) => url,
        Err(error) => {
            let _ = respond_text(request, 400, &format!("bad url: {error}"));
            return;
        }
    };

    let response = route(&method, &url, &mut request, &state);
    match response {
        Ok((status, content_type, body)) => {
            let header = Header::from_bytes("Content-Type", content_type).unwrap();
            let cache = Header::from_bytes("Cache-Control", "no-store").unwrap();
            let response = Response::from_string(body)
                .with_status_code(StatusCode(status))
                .with_header(header)
                .with_header(cache);
            let _ = request.respond(response);
        }
        Err(error) => {
            let body = serde_json::to_string(&json!({"error": format!("{error:#}")}))
                .unwrap_or_else(|_| "{\"error\":\"internal\"}".to_string());
            let header = Header::from_bytes("Content-Type", "application/json; charset=utf-8")
                .unwrap();
            let response = Response::from_string(body)
                .with_status_code(StatusCode(500))
                .with_header(header);
            let _ = request.respond(response);
        }
    }
}

fn route(
    method: &Method,
    url: &Url,
    request: &mut Request,
    state: &Shared,
) -> Result<(u16, &'static str, String)> {
    match (method.as_str(), url.path()) {
        ("GET", "/") => Ok((200, "text/html; charset=utf-8", INDEX_HTML.to_string())),
        ("GET", "/api/status") => {
            let status = state.status.lock().map_err(|_| anyhow!("status lock"))?;
            Ok(json_response(&*status))
        }
        ("GET", "/api/courses") => list_courses(url, state),
        ("GET", "/api/course") => get_course(url, state),
        ("GET", "/api/downloads") => {
            let downloads = state.downloads.lock().map_err(|_| anyhow!("downloads lock"))?;
            Ok(json_response(&*downloads))
        }
        ("POST", "/api/download") => start_download(request, state),
        ("POST", "/api/sync") => start_term_sync(request, state),
        _ => Ok((404, "text/plain; charset=utf-8", "not found".to_string())),
    }
}

fn json_response<T: Serialize>(value: &T) -> (u16, &'static str, String) {
    (
        200,
        "application/json; charset=utf-8",
        serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()),
    )
}

fn list_courses(url: &Url, state: &Shared) -> Result<(u16, &'static str, String)> {
    let param = |key: &str| {
        url.query_pairs()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    let query = param("q").to_ascii_lowercase();
    let type_filter = param("type");
    let college_filter = param("college");
    let type_key = match type_filter.as_str() {
        "本科" => "1",
        "研究生" => "2",
        _ => "",
    };

    let courses = state.courses.lock().map_err(|_| anyhow!("courses lock"))?;
    let colleges: Vec<String> = courses
        .iter()
        .filter(|course| !course.college.trim().is_empty())
        .map(|course| course.college.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let matches = |course: &CachedCourse| {
        if !query.is_empty()
            && !course.title.to_ascii_lowercase().contains(&query)
            && !course.teacher.to_ascii_lowercase().contains(&query)
            && !course.id.contains(&query)
            && !course.kcdm.contains(&query)
        {
            return false;
        }
        if !type_key.is_empty() && course.student_type != type_key {
            return false;
        }
        if !college_filter.is_empty() && course.college != college_filter {
            return false;
        }
        true
    };

    let total = courses.iter().filter(|course| matches(course)).count();
    let mut matched: Vec<Value> = courses
        .iter()
        .filter(|course| matches(course))
        .map(|course| {
            json!({
                "id": course.id,
                "title": course.title,
                "teacher": course.teacher,
                "room": course.room,
                "college": course.college,
                "term": course.term,
                "kcdm": course.kcdm,
                "student_type": course.student_type,
                "sessions": course.sessions.len(),
                "mapped": course.sessions.iter().any(|session| !session.media.is_empty()),
            })
        })
        .collect();
    matched.sort_by(|a, b| {
        a.get("title")
            .and_then(|value| value.as_str())
            .cmp(&b.get("title").and_then(|value| value.as_str()))
    });
    matched.truncate(MAX_SEARCH_RESULTS);
    Ok(json_response(&json!({
        "total": total,
        "courses": matched,
        "colleges": colleges,
        "types": ["本科", "研究生"],
    })))
}

fn get_course(url: &Url, state: &Shared) -> Result<(u16, &'static str, String)> {
    let id = url
        .query_pairs()
        .find(|(key, _)| key == "id")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    if id.is_empty() {
        bail!("缺少 id");
    }

    let needs_fetch = {
        let courses = state.courses.lock().map_err(|_| anyhow!("courses lock"))?;
        courses
            .iter()
            .find(|course| course.id == id)
            .map(|course| course.sessions.is_empty())
            .unwrap_or(false)
    };
    if needs_fetch {
        if let Ok(items) = cli::fetch_course_sessions(&state.http, &id) {
            let sessions = sessions_from_items(&items);
            let had_sessions = !sessions.is_empty();
            if let Ok(mut courses) = state.courses.lock() {
                if let Some(course) = courses.iter_mut().find(|course| course.id == id) {
                    apply_detail_metadata(course, &items);
                    course.sessions = sessions;
                    course.sessions_updated_at = now_secs();
                }
            }
            if had_sessions {
                if let Ok(mut status) = state.status.lock() {
                    status.mapped += 1;
                }
            }
            let term = state
                .status
                .lock()
                .map(|status| status.term.clone())
                .unwrap_or_default();
            if !term.is_empty() {
                if let Ok(courses) = state.courses.lock() {
                    let _ = save_cache(&term, &courses);
                }
            }
        }
    }

    let courses = state.courses.lock().map_err(|_| anyhow!("courses lock"))?;
    let Some(course) = courses.iter().find(|course| course.id == id) else {
        return Ok((404, "text/plain; charset=utf-8", "course not found".to_string()));
    };
    Ok(json_response(course))
}

fn start_download(request: &mut Request, state: &Shared) -> Result<(u16, &'static str, String)> {
    let body = read_body(request)?;
    let value: Value = serde_json::from_str(&body).context("parse download body")?;
    let course_id = value
        .get("course_id")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    let sub_id = value
        .get("sub_id")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if course_id.is_empty() || sub_id.is_empty() {
        bail!("缺少 course_id 或 sub_id");
    }

    let (course_name, course_teacher, course_room, course_term, session) = {
        let courses = state.courses.lock().map_err(|_| anyhow!("courses lock"))?;
        let course = courses
            .iter()
            .find(|course| course.id == course_id)
            .ok_or_else(|| anyhow!("course not found"))?;
        let session = course
            .sessions
            .iter()
            .find(|session| session.sub_id == sub_id)
            .ok_or_else(|| anyhow!("session not found"))?;
        if session.media.is_empty() {
            bail!("该回放没有媒体地址");
        }
        (
            course.title.clone(),
            course.teacher.clone(),
            course.room.clone(),
            course.term.clone(),
            session.clone(),
        )
    };

    let job_id = format!("{course_id}-{sub_id}");
    {
        let mut downloads = state.downloads.lock().map_err(|_| anyhow!("downloads lock"))?;
        if let Some(existing) = downloads.iter().find(|job| job.id == job_id) {
            if matches!(existing.state.as_str(), "queued" | "downloading" | "merging" | "done") {
                return Ok(json_response(&json!({"id": job_id, "existing": true})));
            }
        }
        let active = downloads
            .iter()
            .filter(|job| matches!(job.state.as_str(), "queued" | "downloading" | "merging"))
            .count();
        if active >= MAX_ACTIVE_DOWNLOADS {
            bail!("当前已有 {active} 个下载任务，请稍后再试");
        }
        downloads.insert(
            0,
            DownloadJob {
                id: job_id.clone(),
                course: course_name.clone(),
                title: session.title.clone(),
                state: "queued".to_string(),
                downloaded: 0,
                total: 0,
                detail: "排队中".to_string(),
                path: String::new(),
                error: String::new(),
            },
        );
    }

    let replay = Replay {
        course_id: course_id.clone(),
        course_name: course_name.clone(),
        replay_id: session.sub_id.clone(),
        sub_title: session.title.clone(),
        lecturer: course_teacher,
        record_time: session.begin.clone(),
        page_url: String::new(),
        media: session.media.clone(),
        guid: session.guid.clone(),
        room: course_room,
        term: course_term,
        start_at: session.begin.clone(),
        duration_secs: session.duration_secs,
        ..Default::default()
    };
    let title = format!("{course_name} · {}", session.title);
    let state_for_thread = state.clone();
    thread::spawn(move || {
        run_download(state_for_thread, job_id, replay, title);
    });
    Ok(json_response(&json!({"id": format!("{course_id}-{sub_id}")})))
}

fn start_term_sync(request: &mut Request, state: &Shared) -> Result<(u16, &'static str, String)> {
    let body = read_body(request)?;
    let value: Value = serde_json::from_str(&body).context("parse sync body")?;
    let term = value
        .get("term")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if term.is_empty() {
        bail!("缺少 term");
    }
    {
        let status = state.status.lock().map_err(|_| anyhow!("status lock"))?;
        if status.syncing {
            return Ok((409, "application/json; charset=utf-8", "{\"error\":\"正在同步\"}".to_string()));
        }
    }
    let cached = load_cache(&term);
    if !cached.is_empty() {
        let mapped = cached.iter().filter(|course| !course.sessions.is_empty()).count();
        let count = cached.len();
        if let Ok(mut courses) = state.courses.lock() {
            *courses = cached;
        }
        if let Ok(mut status) = state.status.lock() {
            status.term = term.clone();
            status.courses = count;
            status.mapped = mapped;
            status.phase = "已加载缓存，准备刷新".to_string();
        }
    } else if let Ok(mut courses) = state.courses.lock() {
        courses.clear();
    }
    start_sync(state.clone(), term.clone());
    Ok(json_response(&json!({"term": term, "syncing": true})))
}

fn read_body(request: &mut Request) -> Result<String> {
    let mut body = String::new();
    request
        .as_reader()
        .read_to_string(&mut body)
        .context("read request body")?;
    Ok(body)
}

fn respond_text(request: Request, status: u16, text: &str) -> Result<()> {
    let response = Response::from_string(text.to_string())
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes("Content-Type", "text/plain; charset=utf-8").unwrap());
    request.respond(response).map_err(|error| anyhow!("respond: {error}"))
}

fn run_download(state: Shared, job_id: String, replay: Replay, title: String) {
    update_job(&state, &job_id, |job| {
        job.state = "downloading".to_string();
        job.detail = "准备下载".to_string();
    });

    let (tx, rx) = std::sync::mpsc::channel::<DownloadEvent>();
    let consumer_state = state.clone();
    let consumer_id = job_id.clone();
    let consumer = thread::spawn(move || {
        for event in rx {
            match event {
                DownloadEvent::Progress {
                    downloaded,
                    total,
                    detail,
                    merging,
                    ..
                } => {
                    update_job(&consumer_state, &consumer_id, |job| {
                        job.downloaded = downloaded;
                        job.total = total;
                        job.detail = detail;
                        if merging {
                            job.state = "merging".to_string();
                        }
                    });
                }
                DownloadEvent::Done { path, skipped, .. } => {
                    update_job(&consumer_state, &consumer_id, |job| {
                        job.state = if skipped {
                            "done".to_string()
                        } else {
                            "done".to_string()
                        };
                        job.path = path.display().to_string();
                        job.detail = if skipped {
                            "已存在".to_string()
                        } else {
                            "完成".to_string()
                        };
                    });
                }
                DownloadEvent::Failed { error, .. } => {
                    update_job(&consumer_state, &consumer_id, |job| {
                        job.state = "failed".to_string();
                        job.error = error;
                    });
                }
                DownloadEvent::Stopped { .. } => {
                    update_job(&consumer_state, &consumer_id, |job| {
                        job.state = "failed".to_string();
                        job.error = "已停止".to_string();
                    });
                }
                DownloadEvent::Paused { .. } => {}
            }
        }
    });

    let config = AppConfig::load();
    let output = config.download_path();
    let ffmpeg = ffmpeg::resolve(&config.ffmpeg);
    let control = DownloadControl::new();
    let result = (|| -> Result<PathBuf> {
        let prepared = download::download_network(
            &state.http,
            &replay,
            &output,
            1,
            &job_id,
            control.as_ref(),
            &tx,
        )?;
        match prepared {
            Prepared::Skipped { path } | Prepared::Complete { path } => Ok(path),
            Prepared::Stopped => Err(anyhow!("已停止")),
            Prepared::Hls(prepared_hls) => {
                match download::merge_hls(
                    prepared_hls,
                    &ffmpeg,
                    1,
                    &job_id,
                    &title,
                    control.as_ref(),
                    &tx,
                )? {
                    MergeOutcome::Completed(path) => Ok(path),
                    MergeOutcome::Stopped => Err(anyhow!("已停止")),
                }
            }
        }
    })();

    drop(tx);
    let _ = consumer.join();

    match result {
        Ok(path) => update_job(&state, &job_id, |job| {
            job.state = "done".to_string();
            job.path = path.display().to_string();
            job.detail = "完成".to_string();
        }),
        Err(error) => update_job(&state, &job_id, |job| {
            job.state = "failed".to_string();
            job.error = format!("{error:#}");
        }),
    }
}

fn update_job(state: &Shared, id: &str, apply: impl FnOnce(&mut DownloadJob)) {
    if let Ok(mut downloads) = state.downloads.lock() {
        if let Some(job) = downloads.iter_mut().find(|job| job.id == id) {
            apply(job);
        }
    }
}
