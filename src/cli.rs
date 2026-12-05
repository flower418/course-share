//! Minimal live probe for the dean / onlineroomse / Haoxue chains.
//!
//! Usage:
//!   course-share probe --online --course "课程名" [--date 2026-11-23]
//!   course-share probe --online --course-id 209994
//!   course-share probe --online --list-day --date 2026-11-23
//!   course-share probe --course "课程名" [--term 26-27-1] [--dean-only]
//!                      [--download] [--out DIR] [--limit N]
//!
//! The `--online` mode is the one that can reach courses the user did not
//! enroll in: it uses the onlineroomse "all courses for a day" API, then
//! `schedule/search-live-course-list` for the course's sub_content.
//!
//! This intentionally reuses the app's login, media and download modules.
//! It is a diagnostic tool, not a bulk crawler.

use crate::auth::{self, LoginOutcome, PendingLogin, VerificationKind};
use crate::blackboard::{Course, Replay};
use crate::config::AppConfig;
use crate::download::{self, DownloadControl, DownloadEvent, MergeOutcome, Prepared};
use crate::ffmpeg;
use crate::haoxue;
use crate::http::Http;
use crate::media;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Datelike, Local, NaiveDate};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use url::Url;

const DEAN_URL: &str = "https://dean.pku.edu.cn/service/web/courseSearch_do.php";
const DEAN_PAGE_SIZE: usize = 10;
const ONLINE_HEADERS: &[(&str, &str)] = &[
    ("Referer", "https://onlineroomse.pku.edu.cn/"),
    ("Origin", "https://onlineroomse.pku.edu.cn"),
    ("X-Requested-With", "XMLHttpRequest"),
    ("Accept", "application/json, text/plain, */*"),
];
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/135.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
struct DeanCourse {
    kch: String,
    kcmc: String,
    teacher: String,
    college: String,
    class_no: String,
    credits: String,
    time: String,
    note: String,
}

struct Options {
    course: Option<String>,
    term: String,
    dean_only: bool,
    download: bool,
    out: Option<PathBuf>,
    limit: usize,
    online: bool,
    date: String,
    course_id: Option<String>,
    list_day: bool,
}

pub fn is_probe() -> bool {
    std::env::args().nth(1).as_deref() == Some("probe")
}

pub fn run() -> Result<()> {
    let options = Options::parse()?;
    if options.online {
        return run_online(&options);
    }
    let course_name = options
        .course
        .clone()
        .ok_or_else(|| anyhow!("缺少 --course <课程名>"))?;
    println!("==> 学期：{}（{}）", options.term, term_label(&options.term));

    let courses = dean_search(&options.term, &course_name, options.limit)?;
    let dean = if courses.is_empty() {
        if options.dean_only {
            bail!(
                "dean 没有找到课程“{}”。检查 --term，或换一个关键词。",
                course_name
            );
        }
        println!(
            "==> dean 没找到“{}”；跳过 dean，直接用这个关键词查好学。",
            course_name
        );
        None
    } else {
        println!("==> dean 找到 {} 门课：", courses.len());
        for (index, course) in courses.iter().enumerate() {
            println!(
                "  [{}] {} | {} | 教师: {} | 院系: {} | 学分: {} | 班号: {}",
                index + 1,
                course.kch,
                course.kcmc,
                empty_as_dash(&course.teacher),
                empty_as_dash(&course.college),
                empty_as_dash(&course.credits),
                empty_as_dash(&course.class_no)
            );
            if !course.time.is_empty() {
                println!("      时间: {}", course.time);
            }
            if !course.note.is_empty() {
                println!("      备注: {}", course.note);
            }
        }
        if options.dean_only {
            println!("==> --dean-only：只验证课程目录，不登录好学。");
            return Ok(());
        }
        courses.into_iter().next()
    };

    let http = login_haoxue()?;
    println!(
        "==> 会话：_token={} _token2={}",
        http.cookie_value("_token").is_some(),
        http.cookie_value("_token2").is_some()
    );

    let course = match dean {
        Some(dean) => Course {
            id: format!("{}-{}", dean.kch, dean.class_no),
            name: dean.kcmc.clone(),
            teacher: dean.teacher.clone(),
            term: term_label(&options.term),
            url: String::new(),
        },
        None => Course {
            id: "haoxue-probe".to_string(),
            name: course_name.clone(),
            teacher: String::new(),
            term: term_label(&options.term),
            url: String::new(),
        },
    };

    println!("==> 好学搜索：{}", course.name);
    match haoxue::search_courses(&http, &course.name) {
        Ok(candidates) => {
            if candidates.is_empty() {
                println!("  （好学搜索没有候选）");
            }
            for item in candidates.iter().take(10) {
                println!(
                    "  course_id={} | {} | 教师: {} | 学期: {} | 院系: {}",
                    field(item, "course_id"),
                    field(item, "course_name"),
                    empty_as_dash(&field(item, "course_teacher")),
                    empty_as_dash(&field(item, "course_term")),
                    empty_as_dash(&field(item, "course_college"))
                );
            }
        }
        Err(error) => {
            println!("==> 好学搜索失败：{error:#}");
        }
    }

    println!("==> 拉取回放列表（可能触发 sub_id 扫描，请稍候）...");
    let replays = haoxue::list_replays(&http, &course).context("好学回放列表")?;
    if replays.is_empty() {
        bail!(
            "好学没有返回回放。可能课程名不匹配、该课没有录像，或账号看不到这门课。"
        );
    }
    println!("==> 好学返回 {} 条回放：", replays.len());
    for (index, replay) in replays.iter().enumerate().take(20) {
        println!(
            "  [{}] {} | {} | 媒体 {} 条 | guid={}",
            index + 1,
            empty_as_dash(&replay.sub_title),
            empty_as_dash(&replay.record_time),
            replay.media.len(),
            empty_as_dash(&replay.guid)
        );
    }

    let first = replays
        .first()
        .ok_or_else(|| anyhow!("没有第一条回放"))?;
    if first.media.is_empty() {
        bail!("第一条回放没有媒体地址");
    }
    println!("==> 第一条媒体候选：");
    for (index, media) in first.media.iter().take(5).enumerate() {
        println!("  [{}] {} ({})", index + 1, media.url, media.kind);
    }

    println!("==> 检查 AES key（这一步会真正验证 _token）...");
    if let Err(error) = check_key(&http, first) {
        println!("==> key 检查失败：{error:#}");
        println!(
            "    提示：需要有效的 _token。先打开任意一条自己的回放触发 casapi，\
             或重新登录好学 / 导入包含 _token 的 Cookie。"
        );
        return Err(error);
    }

    if options.download {
        download_replay(&http, first, options.out.as_deref())?;
    } else {
        println!("==> 未指定 --download，跳过下载。");
    }
    Ok(())
}

/// The live, non-enrolled path: onlineroomse all-course search for one day,
/// then the course's schedule detail (which already contains `sub_content`).
fn run_online(options: &Options) -> Result<()> {
    let mut http = Http::new(AppConfig::cookie_path()).context("初始化 Cookie 存储")?;
    if http.cookie_value("_token").is_none() {
        println!("==> 当前没有 _token，尝试好学登录...");
        http = login_haoxue()?;
    }
    if http.cookie_value("_token").is_none() {
        bail!(
            "仍然没有 _token：先打开任意一条自己的回放触发 casapi，或导入包含 _token 的 Cookie"
        );
    }
    println!("==> _token 已就绪；查询日期：{}", options.date);

    let day = if options.course_id.is_none() || options.list_day {
        let day = fetch_day_courses(&http, &options.date)?;
        let unique_ids: HashSet<String> = day.iter().map(|item| field(item, "id")).collect();
        let unique_titles: HashSet<String> = day.iter().map(|item| field(item, "title")).collect();
        println!(
            "==> 当天 {} 个时段，{} 个 course_id，{} 个课程名",
            day.len(),
            unique_ids.len(),
            unique_titles.len()
        );
        day
    } else {
        Vec::new()
    };

    if options.list_day {
        let mut seen = HashSet::new();
        for item in &day {
            let id = field(item, "id");
            if !seen.insert(id.clone()) {
                continue;
            }
            println!(
                "  {} | {} | 教师: {} | 教室: {} | sub_id={}",
                id,
                field(item, "title"),
                empty_as_dash(&field(item, "lecturer_name")),
                empty_as_dash(&field(item, "room_name")),
                empty_as_dash(&field(item, "sub_id"))
            );
        }
        return Ok(());
    }

    let (course_id, course_title) = if let Some(course_id) = &options.course_id {
        (course_id.clone(), String::new())
    } else {
        let needle = options.course.as_deref().unwrap_or("").trim();
        if needle.is_empty() {
            bail!("--online 需要 --course 或 --course-id");
        }
        let matches: Vec<&Value> = day
            .iter()
            .filter(|item| field(item, "title").contains(needle))
            .collect();
        if matches.is_empty() {
            println!("==> 当天没有课程名包含“{needle}”；前 20 门课：");
            let mut seen = HashSet::new();
            for item in &day {
                let id = field(item, "id");
                if seen.insert(id.clone()) {
                    println!("  {} | {}", id, field(item, "title"));
                    if seen.len() >= 20 {
                        break;
                    }
                }
            }
            bail!("没有匹配的课程；换 --course 或 --date");
        }
        let first = matches[0];
        (field(first, "id"), field(first, "title"))
    };
    println!(
        "==> 目标课程：course_id={} {}",
        course_id,
        empty_as_dash(&course_title)
    );

    let sessions = fetch_course_sessions(&http, &course_id)?;
    if sessions.is_empty() {
        bail!("course_id={course_id} 没有回放时段");
    }
    println!("==> 返回 {} 个时段：", sessions.len());

    let mut first_replay = None;
    for (index, item) in sessions.iter().enumerate() {
        let candidates = session_media(item);
        let begin = crate::onlineroomse::format_timestamp_value(&field(item, "course_begin"));
        println!(
            "  [{}] {} | {} | 媒体 {} 条 | sub_id={}",
            index + 1,
            empty_as_dash(&field(item, "sub_title")),
            empty_as_dash(&begin),
            candidates.len(),
            empty_as_dash(&field(item, "sub_id"))
        );
        if first_replay.is_none() && !candidates.is_empty() {
            first_replay = Some(replay_from_session(item, candidates));
        }
    }

    let replay = first_replay.ok_or_else(|| anyhow!("所有时段都没有媒体地址"))?;
    println!("==> 第一条媒体候选：");
    for (index, media) in replay.media.iter().take(5).enumerate() {
        println!("  [{}] {} ({})", index + 1, media.url, media.kind);
    }

    println!("==> 检查 AES key（这一步会真正验证 _token）...");
    if let Err(error) = check_key(&http, &replay) {
        println!("==> key 检查失败：{error:#}");
        println!(
            "    提示：需要有效的 _token。先打开任意一条自己的回放触发 casapi，\
             或重新登录好学 / 导入包含 _token 的 Cookie。"
        );
        return Err(error);
    }

    if options.download {
        download_replay(&http, &replay, options.out.as_deref())?;
    } else {
        println!("==> 未指定 --download，跳过下载。");
    }
    Ok(())
}

pub(crate) fn fetch_day_courses(http: &Http, date: &str) -> Result<Vec<Value>> {
    let mut url = Url::parse(
        "https://onlineroomse.pku.edu.cn/courseapi/v2/course-live/search-live-course-list",
    )
    .context("build onlineroomse day URL")?;
    url.query_pairs_mut()
        .append_pair("search_time", date)
        .append_pair("tenant", "226")
        .append_pair("need_time_quantum", "1")
        .append_pair("unique_course", "1")
        .append_pair("with_sub_duration", "1")
        .append_pair("with_sub_data", "1");
    let value = http
        .get_json(url.as_str(), ONLINE_HEADERS)
        .context("查询 onlineroomse 当日课程")?;
    ensure_code_zero(&value)?;

    let mut items = Vec::new();
    if let Some(groups) = value.get("list").and_then(|value| value.as_array()) {
        for group in groups {
            if let Some(list) = group.get("list").and_then(|value| value.as_array()) {
                items.extend(list.iter().cloned());
            }
        }
    }
    Ok(items)
}

pub(crate) fn fetch_course_sessions(http: &Http, course_id: &str) -> Result<Vec<Value>> {
    let mut url = Url::parse(
        "https://onlineroomse.pku.edu.cn/courseapi/v2/schedule/search-live-course-list",
    )
    .context("build onlineroomse schedule URL")?;
    url.query_pairs_mut()
        .append_pair("course_id", course_id)
        .append_pair("all", "1")
        .append_pair("with_sub_data", "1")
        .append_pair("with_room_data", "1")
        .append_pair("show_all", "1")
        .append_pair("show_delete", "2");
    let value = http
        .get_json(url.as_str(), ONLINE_HEADERS)
        .context("查询 onlineroomse 课程详情")?;
    ensure_code_zero(&value)?;
    Ok(value
        .get("list")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default())
}

/// A course's lessons without their media details: much lighter than
/// `fetch_course_sessions`, still carrying the college and each lesson's
/// `sub_status` (6 = recorded).
pub(crate) fn fetch_course_overview(http: &Http, course_id: &str) -> Result<Vec<Value>> {
    let mut url = Url::parse(
        "https://onlineroomse.pku.edu.cn/courseapi/v2/schedule/search-live-course-list",
    )
    .context("build onlineroomse schedule URL")?;
    url.query_pairs_mut()
        .append_pair("course_id", course_id)
        .append_pair("all", "1")
        .append_pair("show_all", "1")
        .append_pair("show_delete", "2");
    let value = http
        .get_json(url.as_str(), ONLINE_HEADERS)
        .context("查询 onlineroomse 课程概况")?;
    ensure_code_zero(&value)?;
    Ok(value
        .get("list")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default())
}

fn ensure_code_zero(value: &Value) -> Result<()> {
    let code = value
        .get("code")
        .and_then(|value| value.as_i64())
        .unwrap_or(-1);
    if code != 0 {
        bail!(
            "onlineroomse 返回 code {code}: {}",
            value
                .get("msg")
                .and_then(|value| value.as_str())
                .unwrap_or("")
        );
    }
    Ok(())
}

pub(crate) fn session_media(item: &Value) -> Vec<media::MediaCandidate> {
    let sub_content = field(item, "sub_content");
    if sub_content.trim().is_empty() {
        return Vec::new();
    }
    media::extract_media_candidates(&sub_content)
}

pub(crate) fn replay_from_session(item: &Value, media: Vec<media::MediaCandidate>) -> Replay {
    let info: Value = serde_json::from_str(&field(item, "information")).unwrap_or(Value::Null);
    let begin = field(item, "course_begin");
    let end = field(item, "course_over");
    let duration = parse_i64(&end).saturating_sub(parse_i64(&begin)).max(0);
    let term = match (field(&info, "kkxn"), field(&info, "kkxq")) {
        (year, semester) if !year.is_empty() && !semester.is_empty() => {
            format!("{year}学年第{semester}学期")
        }
        _ => String::new(),
    };
    let lecturer = {
        let name = field(item, "lecturer_name");
        if name.is_empty() {
            field(item, "realname")
        } else {
            name
        }
    };
    Replay {
        course_id: field(item, "id"),
        course_name: field(item, "title"),
        replay_id: field(item, "sub_id"),
        sub_title: field(item, "sub_title"),
        lecturer,
        record_time: crate::onlineroomse::format_timestamp_value(&begin),
        page_url: String::new(),
        media,
        guid: field(item, "resource_guid"),
        room: field(item, "room_name"),
        term,
        kcwybm: field(item, "kcwybm"),
        kcdm: field(&info, "kcdm"),
        college: field(item, "structure_name"),
        start_at: crate::onlineroomse::format_timestamp_value(&begin),
        end_at: crate::onlineroomse::format_timestamp_value(&end),
        duration_secs: duration,
        file_size: 0,
        resource_id: String::new(),
        sub_status: field(item, "sub_status"),
        playback_status: String::new(),
        ..Default::default()
    }
}

fn parse_i64(value: &str) -> i64 {
    value.trim().parse().unwrap_or(0)
}

impl Options {
    fn parse() -> Result<Self> {
        let mut course = None;
        let mut term = current_term();
        let mut dean_only = false;
        let mut download = false;
        let mut out = None;
        let mut limit = 20usize;
        let mut online = false;
        let mut date = Local::now().format("%Y-%m-%d").to_string();
        let mut course_id = None;
        let mut list_day = false;

        let mut args = std::env::args().skip(2);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--course" | "-c" => course = args.next(),
                "--term" | "-t" => {
                    if let Some(value) = args.next() {
                        term = value;
                    }
                }
                "--dean-only" => dean_only = true,
                "--download" => download = true,
                "--out" => out = args.next().map(PathBuf::from),
                "--limit" => {
                    limit = args
                        .next()
                        .and_then(|value| value.parse::<usize>().ok())
                        .unwrap_or(20)
                        .clamp(1, 200);
                }
                "--online" => online = true,
                "--date" => {
                    if let Some(value) = args.next() {
                        NaiveDate::parse_from_str(&value, "%Y-%m-%d")
                            .with_context(|| format!("--date 需要 YYYY-MM-DD：{value}"))?;
                        date = value;
                    }
                }
                "--course-id" => course_id = args.next(),
                "--list-day" => list_day = true,
                "--help" | "-h" => {
                    print_help();
                    std::process::exit(0);
                }
                other => bail!("未知参数 {other}；用 --help 查看用法"),
            }
        }

        if !online && course.is_none() {
            bail!("缺少 --course <课程名>；用 --help 查看用法");
        }
        if online && course.is_none() && course_id.is_none() && !list_day {
            bail!("--online 需要 --course、--course-id 或 --list-day 之一");
        }

        Ok(Self {
            course,
            term,
            dean_only,
            download,
            out,
            limit,
            online,
            date,
            course_id,
            list_day,
        })
    }
}

fn print_help() {
    println!(
        r#"course-share probe —— 验证“未选课课程能否查到回放并下载”

在线模式（推荐，能覆盖未选课课程）:
  course-share probe --online --course "课程名" [--date 2026-11-23]
  course-share probe --online --course-id 209994
  course-share probe --online --list-day --date 2026-11-23

  说明:
    --online     使用 onlineroomse 的全校课程接口，不受选课关系限制
    --date       查询哪一天的课程，默认今天
    --course     在当天课程里按课程名模糊匹配
    --course-id  直接查某个 onlineroomse course_id
    --list-day   只列出当天全部课程，不解析媒体

教务部 / 好学模式:
  course-share probe --course "课程名" [--term 26-27-1] [--dean-only]

选项:
  --course, -c <名称>   课程名关键词
  --term, -t <学期>     学年学期，如 26-27-1；默认按当前日期推断
  --dean-only           只查教务部课程目录，不登录
  --download            验证通过后下载第一条回放
  --out <目录>          下载目录；默认使用 AppConfig 的 download_dir
  --limit <N>           dean 最多显示多少条，默认 20
  --help, -h            显示帮助

环境变量:
  COURSE_SHARE_USERNAME  好学登录学号（否则交互输入）
  COURSE_SHARE_PASSWORD  好学登录密码（否则交互输入）

说明:
  在线模式只需 _token（打开过任意回放或登录过好学即可）。
  它只做小规模探测：按天列课 → 查 course_id → 拉 sub_content →
  取 m3u8 → 带 _token 取 AES key。不会批量爬取全校。
"#
    );
}

fn dean_search(term: &str, name: &str, limit: usize) -> Result<Vec<DeanCourse>> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .context("build dean client")?;

    let mut courses = Vec::new();
    let mut start = 0usize;

    loop {
        let start_text = start.to_string();
        let form = [
            ("coursename", name),
            ("teachername", ""),
            ("yearandseme", term),
            ("coursetype", "0"),
            ("yuanxi", "0"),
            ("startrow", start_text.as_str()),
        ];
        let response = client
            .post(DEAN_URL)
            .header("Referer", "https://dean.pku.edu.cn/")
            .header("Origin", "https://dean.pku.edu.cn")
            .header("User-Agent", USER_AGENT)
            .form(&form)
            .send()
            .context("请求 dean 课程查询")?;
        let status = response.status();
        let text = response.text().context("读取 dean 响应")?;
        if !status.is_success() {
            bail!(
                "dean 返回 HTTP {}：{}",
                status.as_u16(),
                snippet(&text)
            );
        }
        let value: Value = serde_json::from_str(&text).context("解析 dean JSON")?;
        let api_status = value
            .get("status")
            .and_then(|item| item.as_str())
            .unwrap_or("");
        if api_status == "no" {
            break;
        }
        if api_status != "ok" {
            bail!("dean 返回非 ok：{}", snippet(&text));
        }

        let total = as_usize(value.get("count"));
        let list = value
            .get("courselist")
            .and_then(|item| item.as_array())
            .cloned()
            .unwrap_or_default();
        if list.is_empty() {
            break;
        }

        for item in &list {
            courses.push(DeanCourse {
                kch: strip_html(&field(item, "kch")),
                kcmc: strip_html(&field(item, "kcmc")),
                teacher: strip_html(&field(item, "teacher")),
                college: strip_html(&field(item, "kkxsmc")),
                class_no: strip_html(&field(item, "jxbh")),
                credits: strip_html(&field(item, "xf")),
                time: strip_html(&field(item, "sksj")),
                note: strip_html(&field(item, "bz")),
            });
            if courses.len() >= limit {
                break;
            }
        }

        if courses.len() >= limit || list.len() < DEAN_PAGE_SIZE {
            break;
        }
        if total > 0 && start + DEAN_PAGE_SIZE >= total {
            break;
        }
        start += DEAN_PAGE_SIZE;
        std::thread::sleep(Duration::from_millis(120));
    }

    Ok(courses)
}

fn login_haoxue() -> Result<Http> {
    let cookie_path = AppConfig::cookie_path();
    let http = Http::new(&cookie_path).context("初始化 Cookie 存储")?;
    if haoxue::session_valid(&http) {
        haoxue::normalize_cookies(&http);
        let _ = http.save_cookies();
        println!("==> 复用已保存的好学会话");
        return Ok(http);
    }

    let username = env_or_prompt("COURSE_SHARE_USERNAME", "学号")?;
    if std::env::var_os("COURSE_SHARE_PASSWORD").is_none() {
        eprintln!("（密码会回显；可设置 COURSE_SHARE_PASSWORD 环境变量避免）");
    }
    let password = env_or_prompt("COURSE_SHARE_PASSWORD", "密码")?;

    let mut outcome = auth::begin_haoxue_login(&username, &password, &cookie_path)
        .context("发起好学登录")?;
    for _ in 0..6 {
        match outcome {
            LoginOutcome::Success(http) => {
                haoxue::normalize_cookies(&http);
                let _ = http.save_cookies();
                return Ok(http);
            }
            LoginOutcome::Failed(message) => bail!("好学登录失败：{message}"),
            LoginOutcome::Verification(pending) => {
                let code = prompt_verification(&pending)?;
                outcome = auth::resume_login(pending, code).context("提交验证码")?;
            }
        }
    }
    bail!("好学登录尝试次数过多")
}

fn prompt_verification(pending: &PendingLogin) -> Result<String> {
    match pending.challenge.kind {
        VerificationKind::Captcha => {
            let path = AppConfig::data_dir().join("captcha.png");
            auth::fetch_captcha(pending, &path).context("获取图形验证码")?;
            println!("==> 验证码图片：{}", path.display());
            open_file(&path);
            prompt("图形验证码")
        }
        VerificationKind::Sms => {
            let phone = auth::send_sms_code(pending).context("发送短信验证码")?;
            println!("==> 短信已发送到 {phone}");
            prompt("短信验证码")
        }
        VerificationKind::Otp => prompt("手机令牌 / OTP"),
    }
}

fn check_key(http: &Http, replay: &Replay) -> Result<()> {
    let candidate = replay
        .media
        .first()
        .ok_or_else(|| anyhow!("没有媒体候选"))?;
    if candidate.kind != "hls" {
        println!("==> 媒体类型是 {}，不是 HLS，无需 AES key", candidate.kind);
        return Ok(());
    }

    let page = http
        .get_follow(&candidate.url, 10)
        .context("读取 m3u8 playlist")?;
    if !page.is_success() {
        bail!("m3u8 返回 HTTP {}", page.status);
    }
    let Some(line) = page
        .body
        .lines()
        .find(|line| line.trim_start().starts_with("#EXT-X-KEY"))
    else {
        println!("==> m3u8 没有 EXT-X-KEY（明文 HLS）");
        return Ok(());
    };
    let uri = Regex::new(r#"URI="([^"]+)""#)
        .context("build key regex")?
        .captures(line)
        .and_then(|captures| captures.get(1).map(|value| value.as_str().to_string()))
        .ok_or_else(|| anyhow!("#EXT-X-KEY 没有 URI 属性：{line}"))?;
    let key_url = page
        .final_url
        .join(&uri)
        .with_context(|| format!("解析 key URL {uri}"))?;
    println!("==> 请求 key：{}", key_url);
    let bytes = http
        .get_bytes_follow(key_url.as_str())
        .with_context(|| format!("获取 AES key {key_url}"))?;
    println!("==> key OK，{} 字节", bytes.len());
    Ok(())
}

fn download_replay(http: &Http, replay: &Replay, out: Option<&Path>) -> Result<()> {
    let config = AppConfig::load();
    let output_root = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.download_path());
    let ffmpeg = ffmpeg::resolve(&config.ffmpeg);
    let title = replay.display_title();
    let id = replay.identity();

    let (tx, rx) = std::sync::mpsc::channel();
    let printer = std::thread::spawn(move || {
        let mut last = Instant::now() - Duration::from_secs(10);
        for event in rx {
            match event {
                DownloadEvent::Progress {
                    downloaded,
                    total,
                    detail,
                    ..
                } if last.elapsed() >= Duration::from_secs(2) => {
                    let total_text = if total > 0 {
                        format!(" / {}", crate::media::format_bytes(total))
                    } else {
                        String::new()
                    };
                    println!(
                        "    {}（{}{}）",
                        detail,
                        crate::media::format_bytes(downloaded),
                        total_text
                    );
                    last = Instant::now();
                }
                DownloadEvent::Done { path, skipped, .. } => {
                    println!(
                        "==> {}：{}",
                        if skipped { "已存在" } else { "完成" },
                        path.display()
                    );
                }
                DownloadEvent::Failed { error, .. } => {
                    println!("==> 下载失败：{error}");
                }
                DownloadEvent::Stopped { .. } => println!("==> 已停止"),
                DownloadEvent::Paused { .. } => println!("==> 已暂停"),
                _ => {}
            }
        }
    });

    let control = DownloadControl::new();
    println!("==> 开始下载：{} → {}", title, output_root.display());
    let result = (|| -> Result<()> {
        let prepared = download::download_network(
            http,
            replay,
            &output_root,
            1,
            &id,
            control.as_ref(),
            &tx,
        )?;
        match prepared {
            Prepared::Skipped { path } => println!("==> 已存在：{}", path.display()),
            Prepared::Complete { path } => println!("==> 下载完成：{}", path.display()),
            Prepared::Stopped => println!("==> 已停止"),
            Prepared::Hls(prepared_hls) => {
                println!("==> 分片完成，开始 ffmpeg 合并...");
                match download::merge_hls(
                    prepared_hls,
                    &ffmpeg,
                    1,
                    &id,
                    &title,
                    control.as_ref(),
                    &tx,
                )? {
                    MergeOutcome::Completed(path) => {
                        println!("==> 合并完成：{}", path.display())
                    }
                    MergeOutcome::Stopped => println!("==> 已停止"),
                }
            }
        }
        Ok(())
    })();

    drop(tx);
    let _ = printer.join();
    result
}

fn env_or_prompt(key: &str, label: &str) -> Result<String> {
    if let Ok(value) = std::env::var(key) {
        let value = value.trim().to_string();
        if !value.is_empty() {
            return Ok(value);
        }
    }
    prompt(label)
}

fn prompt(label: &str) -> Result<String> {
    print!("{label}: ");
    io::stdout().flush().context("flush stdout")?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).context("读取输入")?;
    let value = line.trim().to_string();
    if value.is_empty() {
        bail!("输入为空");
    }
    Ok(value)
}

fn open_file(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).status();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).status();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .status();
    }
}

pub(crate) fn current_term() -> String {
    let now = Local::now();
    let year = now.year();
    let month = now.month();
    let (start, term) = match month {
        9..=12 => (year, 1),
        1 => (year - 1, 1),
        2..=6 => (year - 1, 2),
        7..=8 => (year - 1, 3),
        _ => (year, 1),
    };
    format!(
        "{:02}-{:02}-{}",
        start.rem_euclid(100),
        (start + 1).rem_euclid(100),
        term
    )
}

fn term_label(term: &str) -> String {
    let parts: Vec<&str> = term.split('-').collect();
    if parts.len() == 3 {
        format!("{}-{}学年第{}学期", parts[0], parts[1], parts[2])
    } else {
        term.to_string()
    }
}

pub(crate) fn field(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn as_usize(value: Option<&Value>) -> usize {
    match value {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0) as usize,
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn strip_html(input: &str) -> String {
    let spaced = input
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
        .replace("</p>", " ");
    let tags = Regex::new(r"(?is)<[^>]*>").expect("tag regex");
    let text = tags.replace_all(&spaced, " ").into_owned();
    let text = text
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn snippet(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

fn empty_as_dash(value: &str) -> &str {
    if value.trim().is_empty() {
        "-"
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn term_labels() {
        assert_eq!(term_label("26-27-1"), "26-27学年第1学期");
        assert_eq!(term_label("25-26-2"), "25-26学年第2学期");
        assert_eq!(term_label("bad"), "bad");
    }

    #[test]
    fn strips_html() {
        assert_eq!(strip_html("<p>姜杰东</p>"), "姜杰东");
        assert_eq!(
            strip_html("<p>星期一(第3节-第4节)</p><p>星期五</p>"),
            "星期一(第3节-第4节) 星期五"
        );
        assert_eq!(strip_html("A&nbsp;B"), "A B");
    }
}
