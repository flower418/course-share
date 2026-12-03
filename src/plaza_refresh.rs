//! "更新回放" for a plaza course: query the live onlineroomse schedule for the
//! course, find lessons that already have media but are missing from the
//! plaza, and publish them so the plaza catches up with the latest lessons.

use crate::blackboard::Course;
use crate::cli;
use crate::haoxue;
use crate::http::Http;
use crate::onlineroomse::value_string;
use crate::share::{CourseGroup, Share, ShareClient};
use anyhow::{anyhow, Result};
use std::collections::HashSet;

pub struct RefreshOutcome {
    /// Lessons with media found on the live schedule.
    pub live: usize,
    /// Of those, how many were missing from the plaza and got published.
    pub added: usize,
    pub errors: Vec<String>,
}

pub fn refresh_course(
    http: &Http,
    backend: &str,
    group: &CourseGroup,
    existing: &[Share],
    uploader: &str,
) -> Result<RefreshOutcome> {
    let live = live_shares(http, group, uploader)?;
    let missing = missing_shares(existing, &live);
    let client = ShareClient::new(backend)?;
    let mut added = 0;
    let mut errors = Vec::new();
    for share in &missing {
        match client.publish(share) {
            Ok(_) => added += 1,
            Err(error) => errors.push(format!("{}：{error:#}", share.replay_title)),
        }
    }
    Ok(RefreshOutcome {
        live: live.len(),
        added,
        errors,
    })
}

/// Every lesson of the course that currently has a resourcese media URL,
/// shaped as plaza shares under the plaza course's id/name.
fn live_shares(http: &Http, group: &CourseGroup, uploader: &str) -> Result<Vec<Share>> {
    let course = Course {
        id: group.course_id.clone(),
        name: group.course_name.clone(),
        teacher: group.teacher.clone(),
        term: group.term.clone(),
        url: String::new(),
    };
    let mut shares = Vec::new();
    let mut last_error = None;
    for live_id in live_course_ids(http, group)? {
        let sessions = match cli::fetch_course_sessions(http, &live_id) {
            Ok(sessions) => sessions,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        for item in &sessions {
            let media = cli::session_media(item);
            if media.is_empty() {
                continue;
            }
            let replay = cli::replay_from_session(item, media);
            if let Some(share) = Share::from_replay(&course, &replay, uploader) {
                shares.push(share);
            }
        }
    }
    if shares.is_empty() {
        if let Some(error) = last_error {
            return Err(error.context("查询学校回放列表"));
        }
    }
    Ok(shares)
}

/// Plaza course ids look like `haoxue-214514`; the number is the live
/// course id. Other plaza courses are matched by name (and teacher) through
/// the Haoxue catalog.
fn live_course_ids(http: &Http, group: &CourseGroup) -> Result<Vec<String>> {
    if let Some(id) = group
        .course_id
        .trim()
        .strip_prefix("haoxue-")
        .filter(|id| !id.is_empty())
    {
        return Ok(vec![id.to_string()]);
    }
    let name = group.course_name.trim();
    if name.is_empty() {
        return Err(anyhow!("广场课程没有课程名，无法查询"));
    }
    let records: Vec<_> = haoxue::search_courses(http, name)?
        .into_iter()
        .filter(|record| value_string(record, &["course_name", "name", "title"]).trim() == name)
        .collect();
    let teacher = group.teacher.trim();
    let by_teacher: Vec<_> = records
        .iter()
        .filter(|record| !teacher.is_empty() && record.to_string().contains(teacher))
        .collect();
    let chosen: Vec<_> = if by_teacher.is_empty() {
        records.iter().collect()
    } else {
        by_teacher
    };
    let ids: Vec<String> = chosen
        .into_iter()
        .map(|record| value_string(record, &["course_id", "id"]))
        .filter(|id| !id.is_empty())
        .collect();
    if ids.is_empty() {
        return Err(anyhow!("好学里没有找到课程“{name}”"));
    }
    Ok(ids)
}

fn share_key(share: &Share) -> String {
    if !share.guid.trim().is_empty() {
        return share.guid.trim().to_string();
    }
    share
        .m3u8_url
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string()
}

fn missing_shares(existing: &[Share], live: &[Share]) -> Vec<Share> {
    let mut seen: HashSet<String> = existing.iter().map(share_key).collect();
    live.iter()
        .filter(|share| seen.insert(share_key(share)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(guid: &str, url: &str) -> Share {
        Share {
            guid: guid.to_string(),
            m3u8_url: url.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn only_new_lessons_are_missing() {
        let existing = vec![share("a", "https://r/a.m3u8"), share("", "https://r/b.m3u8?sig=1")];
        let live = vec![
            share("a", "https://r/a.m3u8"),
            share("", "https://r/b.m3u8?sig=2"),
            share("c", "https://r/c.m3u8"),
            share("c", "https://r/c.m3u8"),
        ];
        let missing = missing_shares(&existing, &live);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].guid, "c");
    }

    /// COURSE_SHARE_LIVE_ID=214514 cargo test live_shares_for_course -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_shares_for_course() {
        let id = std::env::var("COURSE_SHARE_LIVE_ID").unwrap();
        let http = Http::new(crate::config::AppConfig::cookie_path()).unwrap();
        let group = CourseGroup {
            course_id: format!("haoxue-{id}"),
            course_name: "test".to_string(),
            ..Default::default()
        };
        let shares = live_shares(&http, &group, "test").unwrap();
        for share in &shares {
            println!("{} | {} | {}", share.record_date, share.replay_title, share.guid);
        }
        assert!(!shares.is_empty());
    }
}
