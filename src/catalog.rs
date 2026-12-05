//! The school-wide course catalog from onlineroomse ("全部课程"): every
//! course that has a classroom schedule this term, and each course's
//! recorded lessons. Shared by the desktop app and `course-share web`.

use crate::blackboard::Replay;
use crate::cli;
use crate::config::AppConfig;
use crate::http::Http;
use crate::media::MediaCandidate;
use anyhow::{bail, Context, Result};
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize, Deserialize, Default)]
pub(crate) struct CachedSession {
    pub(crate) sub_id: String,
    pub(crate) title: String,
    pub(crate) begin: String,
    pub(crate) begin_unix: i64,
    pub(crate) duration_secs: i64,
    pub(crate) guid: String,
    pub(crate) media: Vec<MediaCandidate>,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub(crate) struct CachedCourse {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) teacher: String,
    pub(crate) room: String,
    pub(crate) college: String,
    pub(crate) term: String,
    pub(crate) kcdm: String,
    #[serde(default)]
    pub(crate) student_type: String,
    #[serde(default)]
    pub(crate) sessions: Vec<CachedSession>,
    #[serde(default)]
    pub(crate) updated_at: i64,
    #[serde(default)]
    pub(crate) sessions_updated_at: i64,
    /// Recorded lessons, from the lightweight overview query.
    #[serde(default)]
    pub(crate) lessons: usize,
    /// When `college` / `lessons` were last read; 0 = never.
    #[serde(default)]
    pub(crate) overview_at: i64,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub(crate) struct CacheFile {
    pub(crate) term: String,
    pub(crate) updated_at: i64,
    pub(crate) courses: Vec<CachedCourse>,
}

pub(crate) fn sessions_from_items(items: &[Value]) -> Vec<CachedSession> {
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

pub(crate) fn parse_info(item: &Value) -> Value {
    let raw = cli::field(item, "information");
    serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)
}

pub(crate) fn format_term(info: &Value) -> String {
    let year = cli::field(info, "kkxn");
    let semester = cli::field(info, "kkxq");
    if year.is_empty() || semester.is_empty() {
        String::new()
    } else {
        format!("{year}学年第{semester}学期")
    }
}

pub(crate) fn apply_detail_metadata(course: &mut CachedCourse, items: &[Value]) {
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

pub(crate) fn term_dates(term: &str) -> (NaiveDate, NaiveDate) {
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

pub(crate) fn current_term_dates() -> (NaiveDate, NaiveDate) {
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

pub(crate) fn cache_paths(term: &str) -> Vec<PathBuf> {
    let file = format!("web-catalog-{term}.json");
    vec![
        AppConfig::data_dir().join(&file),
        std::env::temp_dir().join("course-share").join(&file),
    ]
}

pub(crate) fn load_cache(term: &str) -> Vec<CachedCourse> {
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

pub(crate) fn save_cache(term: &str, courses: &[CachedCourse]) -> Result<()> {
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

pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Fold one course from a day's schedule into the catalog.
pub(crate) fn merge_day_item(map: &mut HashMap<String, CachedCourse>, item: &Value) {
    let id = cli::field(item, "id");
    if id.is_empty() {
        return;
    }
    let entry = map.entry(id.clone()).or_insert_with(|| CachedCourse {
        id: id.clone(),
        ..Default::default()
    });
    apply_detail_metadata(entry, std::slice::from_ref(item));
    entry.updated_at = now_secs();
}

/// The cache file with its timestamp, if one was saved for `term`.
pub(crate) fn load_cache_file(term: &str) -> Option<CacheFile> {
    cache_paths(term).into_iter().find_map(|path| {
        let text = fs::read_to_string(&path).ok()?;
        serde_json::from_str::<CacheFile>(&text).ok()
    })
}

/// The term's days up to today, newest last. With `recent_days`, only the
/// last few of them: courses are already known from earlier syncs, so a
/// refresh only needs the days since.
pub(crate) fn term_days(term: &str, recent_days: Option<i64>) -> Vec<NaiveDate> {
    let (start, end) = term_dates(term);
    let today = Local::now().date_naive();
    let end = end.min(today);
    let start = match recent_days {
        Some(days) => start.max(end - ChronoDuration::days(days)),
        None => start,
    };
    let mut dates = Vec::new();
    let mut date = start;
    while date <= end && dates.len() < 160 {
        dates.push(date);
        date += ChronoDuration::days(1);
    }
    dates
}

/// Refresh the catalog for `term` by reading each day's schedule (a few days
/// at a time), keeping what `cached` already knows. Saves the result.
pub(crate) fn sync_term(
    http: &Http,
    term: &str,
    cached: Vec<CachedCourse>,
    recent_days: Option<i64>,
) -> Result<Vec<CachedCourse>> {
    let dates = term_days(term, recent_days);
    if dates.is_empty() {
        bail!("学期 {term} 还没有开始");
    }
    let days = crate::par::map_limit(&dates, 6, |date| {
        cli::fetch_day_courses(http, &date.format("%Y-%m-%d").to_string())
    });
    let mut map: HashMap<String, CachedCourse> = cached
        .into_iter()
        .map(|course| (course.id.clone(), course))
        .collect();
    let mut failures = Vec::new();
    for (date, day) in dates.iter().zip(days) {
        match day {
            Ok(items) => {
                for item in &items {
                    merge_day_item(&mut map, item);
                }
            }
            Err(error) => failures.push(format!("{date}: {error:#}")),
        }
    }
    if failures.len() == dates.len() {
        bail!("读取课表失败：{}", failures[0]);
    }
    let mut courses: Vec<CachedCourse> = map.into_values().collect();
    courses.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
    let _ = save_cache(term, &courses);
    Ok(courses)
}

/// Fill in the college and recorded-lesson count of courses that lack them
/// (or, with `refresh_older_than`, whose counts are older than that many
/// seconds). Runs a dozen light requests at a time, saving as it goes;
/// `progress` counts finished courses out of the returned total.
pub(crate) fn enrich_overview(
    http: &Http,
    term: &str,
    courses: &mut Vec<CachedCourse>,
    refresh_older_than: Option<i64>,
    progress: &std::sync::atomic::AtomicUsize,
    on_chunk: &dyn Fn(&[CachedCourse]),
) -> usize {
    let now = now_secs();
    let todo: Vec<String> = courses
        .iter()
        .filter(|course| {
            course.overview_at == 0
                || refresh_older_than.is_some_and(|age| now - course.overview_at > age)
        })
        .map(|course| course.id.clone())
        .collect();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (position, course) in courses.iter().enumerate() {
        index.insert(course.id.clone(), position);
    }
    for chunk in todo.chunks(400) {
        let fetched = crate::par::map_limit(chunk, 12, |id| {
            let result = cli::fetch_course_overview(http, id);
            progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            result
        });
        for (id, result) in chunk.iter().zip(fetched) {
            let Ok(items) = result else { continue };
            let Some(&position) = index.get(id) else { continue };
            let course = &mut courses[position];
            apply_detail_metadata(course, &items);
            if let Some(item) = items.first() {
                if course.college.is_empty() {
                    course.college = cli::field(item, "kkxy_name");
                }
            }
            course.lessons = items
                .iter()
                .filter(|item| cli::field(item, "sub_status") == "6")
                .count();
            course.overview_at = now_secs();
        }
        let _ = save_cache(term, courses);
        on_chunk(courses);
    }
    todo.len()
}

/// Terms offered in the term picker: from 24-25 up to the current one,
/// newest first.
pub(crate) fn known_terms() -> Vec<String> {
    let current = cli::current_term();
    let current_start: u32 = current.get(..2).and_then(|y| y.parse().ok()).unwrap_or(26);
    let mut terms = Vec::new();
    for start in 24..=current_start {
        for semester in 1..=2 {
            let term = format!("{:02}-{:02}-{semester}", start, start + 1);
            if term <= current {
                terms.push(term);
            }
        }
    }
    if !terms.contains(&current) {
        terms.push(current);
    }
    terms.reverse();
    terms
}

/// "26-27-1" → "26-27学年第1学期".
pub(crate) fn term_label(term: &str) -> String {
    let parts: Vec<&str> = term.split('-').collect();
    if parts.len() == 3 {
        format!("{}-{}学年第{}学期", parts[0], parts[1], parts[2])
    } else {
        term.to_string()
    }
}

/// One course as the user sees it. The school lists most courses twice (one
/// id per student type) and only one copy carries the recordings, so copies
/// with the same title and teacher are shown as one entry.
#[derive(Clone, Debug, Default)]
pub(crate) struct CatalogCourse {
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) teacher: String,
    pub(crate) college: String,
    pub(crate) term: String,
    pub(crate) ids: Vec<String>,
    pub(crate) undergrad: bool,
    pub(crate) graduate: bool,
    /// Recorded lessons, once known.
    pub(crate) lessons: Option<usize>,
    /// Lowercased title + teacher + college, for search.
    pub(crate) haystack: String,
}

pub(crate) fn group_courses(courses: &[CachedCourse]) -> Vec<CatalogCourse> {
    let mut groups: Vec<CatalogCourse> = Vec::new();
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for course in courses {
        let title = course.title.trim().to_string();
        if title.is_empty() {
            continue;
        }
        let teacher = course.teacher.trim().to_string();
        let slot = *index.entry((title.clone(), teacher.clone())).or_insert_with(|| {
            groups.push(CatalogCourse {
                key: format!("catalog:{title}|{teacher}"),
                title: title.clone(),
                teacher: teacher.clone(),
                ..Default::default()
            });
            groups.len() - 1
        });
        let group = &mut groups[slot];
        group.ids.push(course.id.clone());
        if group.college.is_empty() {
            group.college = course.college.trim().to_string();
        }
        match course.student_type.as_str() {
            "1" => group.undergrad = true,
            "2" => group.graduate = true,
            _ => {}
        }
        if course.overview_at > 0 {
            // The copies are the same lessons listed twice; one of them
            // usually holds the recordings.
            group.lessons = Some(group.lessons.unwrap_or(0).max(course.lessons));
        }
        if group.term.is_empty() {
            group.term = course.term.clone();
        }
    }
    for group in &mut groups {
        group.haystack = format!("{} {} {}", group.title, group.teacher, group.college).to_lowercase();
    }
    groups.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.teacher.cmp(&b.teacher)));
    groups
}

/// Every recorded lesson of a course (all of its ids), newest first.
pub(crate) fn course_replays(http: &Http, ids: &[String]) -> Result<Vec<Replay>> {
    let fetched = crate::par::map_limit(ids, 4, |id| cli::fetch_course_sessions(http, id));
    let mut replays: Vec<Replay> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut last_error = None;
    for result in fetched {
        let items = match result {
            Ok(items) => items,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        for item in &items {
            if cli::field(item, "sub_id").is_empty() {
                continue;
            }
            let media = cli::session_media(item);
            if media.is_empty() {
                continue;
            }
            let replay = cli::replay_from_session(item, media);
            let identity = if replay.guid.is_empty() {
                format!("{}|{}", replay.sub_title, replay.start_at)
            } else {
                replay.guid.clone()
            };
            if seen.insert(identity) {
                replays.push(replay);
            }
        }
    }
    if replays.is_empty() {
        if let Some(error) = last_error {
            return Err(error);
        }
    }
    replays.sort_by(|a, b| b.start_at.cmp(&a.start_at).then_with(|| b.sub_title.cmp(&a.sub_title)));
    Ok(replays)
}

/// Replays of catalog courses opened before, per term, so reopening a course
/// shows its lessons at once.
#[derive(Default, Serialize, Deserialize)]
struct ReplayCacheFile {
    #[serde(default)]
    courses: HashMap<String, CachedReplays>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CachedReplays {
    pub(crate) fetched_at: i64,
    pub(crate) replays: Vec<Replay>,
}

/// Courses kept per term; the least recently fetched are dropped first.
const REPLAY_CACHE_LIMIT: usize = 150;

fn replay_cache_path(term: &str) -> PathBuf {
    AppConfig::data_dir().join(format!("catalog-replays-{term}.json"))
}

fn load_replay_cache(term: &str) -> ReplayCacheFile {
    fs::read_to_string(replay_cache_path(term))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub(crate) fn cached_replays(term: &str, key: &str) -> Option<CachedReplays> {
    load_replay_cache(term).courses.remove(key)
}

pub(crate) fn store_replays(term: &str, key: &str, replays: &[Replay]) {
    let mut cache = load_replay_cache(term);
    cache.courses.insert(
        key.to_string(),
        CachedReplays {
            fetched_at: now_secs(),
            replays: replays.to_vec(),
        },
    );
    if cache.courses.len() > REPLAY_CACHE_LIMIT {
        let mut ages: Vec<(i64, String)> = cache
            .courses
            .iter()
            .map(|(key, entry)| (entry.fetched_at, key.clone()))
            .collect();
        ages.sort();
        for (_, key) in ages.iter().take(cache.courses.len() - REPLAY_CACHE_LIMIT) {
            cache.courses.remove(key);
        }
    }
    let path = replay_cache_path(term);
    let Ok(data) = serde_json::to_vec(&cache) else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temporary = path.with_extension("json.tmp");
    if fs::write(&temporary, data).and_then(|_| fs::rename(&temporary, &path)).is_err() {
        let _ = fs::remove_file(&temporary);
    }
}

/// Whether cached replays can be shown without asking the school again: the
/// running term gains lessons every week, past terms no longer change.
pub(crate) fn replays_fresh(term: &str, fetched_at: i64) -> bool {
    let max_age = if term == cli::current_term() { 30 * 60 } else { 7 * 24 * 3600 };
    now_secs() - fetched_at < max_age
}

/// The onlineroomse token comes from the Haoxue login; log in again with the
/// saved credentials when it has expired.
pub(crate) fn ensure_online_session(http: Http, username: &str, password: &str) -> Result<Http> {
    if crate::haoxue::session_valid(&http) {
        crate::haoxue::normalize_cookies(&http);
        return Ok(http);
    }
    if username.is_empty() || password.is_empty() {
        bail!("学校课表需要登录：请在登录页填写学号和密码");
    }
    let http = match crate::auth::begin_haoxue_login(username, password, AppConfig::cookie_path())? {
        crate::auth::LoginOutcome::Success(http) => http,
        crate::auth::LoginOutcome::Verification(_) => {
            bail!("登录需要验证码：请先在「我的课程」里打开任意一门课完成验证，再回来")
        }
        crate::auth::LoginOutcome::Failed(message) => bail!("登录失败：{message}"),
    };
    crate::haoxue::normalize_cookies(&http);
    Ok(http)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cached(id: &str, title: &str, teacher: &str, college: &str) -> CachedCourse {
        CachedCourse {
            id: id.to_string(),
            title: title.to_string(),
            teacher: teacher.to_string(),
            college: college.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn groups_duplicate_ids_of_the_same_course() {
        let groups = group_courses(&[
            cached("214510", "深度学习与强化学习", "杨文昊", ""),
            cached("214514", "深度学习与强化学习", "杨文昊", "数学科学学院"),
            cached("1", "深度学习与强化学习", "别的老师", ""),
            cached("2", "", "无名", ""),
        ]);
        assert_eq!(groups.len(), 2);
        let main = groups.iter().find(|g| g.teacher == "杨文昊").unwrap();
        assert_eq!(main.ids, vec!["214510", "214514"]);
        assert_eq!(main.college, "数学科学学院");
        assert!(main.haystack.contains("数学科学学院"));
    }

    #[test]
    fn merges_student_types_and_lesson_counts() {
        let mut undergrad = cached("1", "课", "师", "");
        undergrad.student_type = "1".to_string();
        undergrad.overview_at = 1;
        undergrad.lessons = 0;
        let mut graduate = cached("2", "课", "师", "");
        graduate.student_type = "2".to_string();
        graduate.overview_at = 1;
        graduate.lessons = 17;
        let unknown = cached("3", "新课", "师", "");
        let groups = group_courses(&[undergrad, graduate, unknown]);
        let course = groups.iter().find(|g| g.title == "课").unwrap();
        assert!(course.undergrad && course.graduate);
        assert_eq!(course.lessons, Some(17));
        assert_eq!(groups.iter().find(|g| g.title == "新课").unwrap().lessons, None);
    }

    #[test]
    fn known_terms_end_with_current_and_are_newest_first() {
        let terms = known_terms();
        assert_eq!(terms.first(), Some(&cli::current_term()));
        assert!(terms.contains(&"24-25-1".to_string()));
        assert_eq!(term_label("25-26-2"), "25-26学年第2学期");
    }

    /// Read-only check against the real servers with the app's cookies:
    /// `cargo test catalog::tests::live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_sync_and_course_replays() {
        let http = Http::new(AppConfig::cookie_path()).unwrap();
        let creds = crate::config::Credentials::load();
        let http = ensure_online_session(http, &creds.username, &creds.password).unwrap();
        let term = cli::current_term();
        let cached = load_cache_file(&term).map(|file| file.courses).unwrap_or_default();
        let started = std::time::Instant::now();
        let courses = sync_term(&http, &term, cached, Some(7)).unwrap();
        let groups = group_courses(&courses);
        println!(
            "sync 7 days: {} ids, {} courses in {:.1}s",
            courses.len(),
            groups.len(),
            started.elapsed().as_secs_f32()
        );
        let mut sample: Vec<CachedCourse> = courses
            .iter()
            .filter(|course| course.title == "深度学习与强化学习" || course.title == "机器学习数学导引")
            .cloned()
            .map(|mut course| {
                course.overview_at = 0;
                course
            })
            .collect();
        let progress = std::sync::atomic::AtomicUsize::new(0);
        let started = std::time::Instant::now();
        enrich_overview(&http, "test-only", &mut sample, None, &progress, &|_| {});
        for course in &sample {
            println!(
                "overview {} {} type={} college={} lessons={}",
                course.id, course.title, course.student_type, course.college, course.lessons
            );
        }
        println!("overview of {} in {:.2}s", sample.len(), started.elapsed().as_secs_f32());
        let course = groups
            .iter()
            .find(|course| course.title == "深度学习与强化学习")
            .unwrap();
        let started = std::time::Instant::now();
        let replays = course_replays(&http, &course.ids).unwrap();
        println!(
            "《{}》{} ids={:?}: {} 节回放 in {:.1}s; newest {:?}",
            course.title,
            course.teacher,
            course.ids,
            replays.len(),
            started.elapsed().as_secs_f32(),
            replays.first().map(|r| (&r.sub_title, &r.start_at))
        );
        assert!(!replays.is_empty());
    }
}

