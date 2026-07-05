use crate::speech::HistoryItem;
use chrono::{Duration, Local, NaiveDate, NaiveDateTime};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsRange {
    Today,
    Days7,
    Days30,
    All,
}

pub fn parse_range(s: &str) -> Result<StatsRange, String> {
    match s {
        "today" => Ok(StatsRange::Today),
        "7d" => Ok(StatsRange::Days7),
        "30d" => Ok(StatsRange::Days30),
        "all" => Ok(StatsRange::All),
        other => Err(format!("unknown range: {}", other)),
    }
}

#[derive(Serialize)]
pub struct UsageTotals {
    pub count: u64,
    pub chars: u64,
    pub duration_ms: u64,
    pub avg_wpm: Option<f64>,
}

#[derive(Serialize)]
pub struct DailyBucket {
    pub date: String, // YYYY-MM-DD
    pub count: u64,
    pub chars: u64,
    pub duration_ms: u64,
}

#[derive(Serialize)]
pub struct EngineStat {
    pub engine: Option<String>, // raw asr_engine key; None = saved before this feature
    pub count: u64,
    pub chars: u64,
}

#[derive(Serialize)]
pub struct UsageStats {
    pub range_label: String,
    pub totals: UsageTotals,
    pub daily: Vec<DailyBucket>,
    pub by_engine: Vec<EngineStat>, // sorted by count desc
}

fn parse_ts(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()
}

pub fn compute_usage_stats(items: &[HistoryItem], range: StatsRange) -> UsageStats {
    let now = Local::now().naive_local();
    let today: NaiveDate = now.date();

    // Totals window = literal range. All = effectively everything (bounded by retention anyway).
    let totals_start: NaiveDate = match range {
        StatsRange::Today => today,
        StatsRange::Days7 => today - Duration::days(6),
        StatsRange::Days30 => today - Duration::days(29),
        StatsRange::All => today - Duration::days(365 * 5),
    };

    // Chart window = always >= 7 days for readability.
    let chart_days: i64 = match range {
        StatsRange::Today => 7,
        StatsRange::Days7 => 7,
        StatsRange::Days30 => 30,
        StatsRange::All => 30,
    };
    let chart_start: NaiveDate = today - Duration::days(chart_days - 1);

    let mut count = 0u64;
    let mut chars = 0u64;
    let mut duration_ms = 0u64;

    let mut daily_map: HashMap<NaiveDate, DailyBucket> = HashMap::new();
    for i in 0..chart_days {
        let d = chart_start + Duration::days(i);
        daily_map.insert(
            d,
            DailyBucket {
                date: d.format("%Y-%m-%d").to_string(),
                count: 0,
                chars: 0,
                duration_ms: 0,
            },
        );
    }

    let mut engine_map: HashMap<Option<String>, (u64, u64)> = HashMap::new();

    for item in items {
        let Some(ts) = parse_ts(&item.timestamp) else { continue };
        let d = ts.date();
        let c = item.text.chars().count() as u64;
        let dur = item.audio_duration_ms.unwrap_or(0);

        if d >= chart_start {
            if let Some(b) = daily_map.get_mut(&d) {
                b.count += 1;
                b.chars += c;
                b.duration_ms += dur;
            }
        }

        if d >= totals_start {
            count += 1;
            chars += c;
            duration_ms += dur;
            let e = engine_map.entry(item.engine.clone()).or_insert((0, 0));
            e.0 += 1;
            e.1 += c;
        }
    }

    let avg_wpm = if duration_ms > 0 {
        Some((chars as f64) / (duration_ms as f64 / 60000.0))
    } else {
        None
    };

    let mut by_engine: Vec<EngineStat> = engine_map
        .into_iter()
        .map(|(engine, (cnt, ch))| EngineStat {
            engine,
            count: cnt,
            chars: ch,
        })
        .collect();
    by_engine.sort_by(|a, b| b.count.cmp(&a.count));

    let mut daily: Vec<DailyBucket> = daily_map.into_values().collect();
    daily.sort_by(|a, b| a.date.cmp(&b.date));

    let range_label = match range {
        StatsRange::Today => "今天".to_string(),
        StatsRange::Days7 => "近 7 天".to_string(),
        StatsRange::Days30 => "近 30 天".to_string(),
        StatsRange::All => "全部".to_string(),
    };

    UsageStats {
        range_label,
        totals: UsageTotals {
            count,
            chars,
            duration_ms,
            avg_wpm,
        },
        daily,
        by_engine,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::HistoryItem;

    fn item(text: &str, ts: &str, dur_ms: Option<u64>, engine: Option<&str>) -> HistoryItem {
        HistoryItem {
            id: format!("id-{}", ts),
            text: text.to_string(),
            source: "iPhone".to_string(),
            timestamp: ts.to_string(),
            session_id: None,
            audio_path: None,
            audio_sample_rate: None,
            audio_channels: None,
            audio_bytes: None,
            audio_duration_ms: dur_ms,
            engine: engine.map(|s| s.to_string()),
        }
    }

    fn today_str() -> String {
        Local::now().format("%Y-%m-%d 00:00:00").to_string()
    }

    fn days_ago(n: i64) -> String {
        let d = Local::now().naive_local().date() - Duration::days(n);
        d.format("%Y-%m-%d 12:00:00").to_string()
    }

    #[test]
    fn empty_input_returns_zeros() {
        let s = compute_usage_stats(&[], StatsRange::Days7);
        assert_eq!(s.totals.count, 0);
        assert_eq!(s.totals.chars, 0);
        assert_eq!(s.totals.duration_ms, 0);
        assert!(s.totals.avg_wpm.is_none());
        assert_eq!(s.daily.len(), 7);
        assert!(s.by_engine.is_empty());
        for b in &s.daily {
            assert_eq!(b.count, 0);
        }
    }

    #[test]
    fn single_record_today_counts() {
        let it = item("你好世界", &today_str(), Some(60_000), Some("cloud"));
        let s = compute_usage_stats(&[it], StatsRange::Days7);
        assert_eq!(s.totals.count, 1);
        assert_eq!(s.totals.chars, 4);
        assert_eq!(s.totals.duration_ms, 60_000);
        // 4 chars in 1 min = 4 wpm
        assert_eq!(s.totals.avg_wpm, Some(4.0));
    }

    #[test]
    fn avg_wpm_none_when_no_duration() {
        let it = item("你好", &today_str(), None, Some("local"));
        let s = compute_usage_stats(&[it], StatsRange::Days7);
        assert_eq!(s.totals.count, 1);
        assert_eq!(s.totals.chars, 2);
        assert_eq!(s.totals.duration_ms, 0);
        assert!(s.totals.avg_wpm.is_none());
    }

    #[test]
    fn today_range_excludes_old_records() {
        let old = item("旧", &days_ago(3), Some(1000), Some("cloud"));
        let s = compute_usage_stats(&[old], StatsRange::Today);
        // record 3 days ago is outside "today" totals
        assert_eq!(s.totals.count, 0);
        // but the chart still spans 7 days so the bucket exists
        assert_eq!(s.daily.len(), 7);
    }

    #[test]
    fn range_30d_includes_10_day_old_record() {
        let mid = item("中间", &days_ago(10), Some(1000), Some("cloud"));
        let s7 = compute_usage_stats(&[mid.clone()], StatsRange::Days7);
        let s30 = compute_usage_stats(&[mid], StatsRange::Days30);
        assert_eq!(s7.totals.count, 0); // 10 > 7
        assert_eq!(s30.totals.count, 1); // 10 <= 30
    }

    #[test]
    fn range_boundary_inclusive() {
        // days_ago(6) is the oldest day in a 7-day window (today-6 ..= today); must be included
        let edge = item("edge", &days_ago(6), None, Some("cloud"));
        let s = compute_usage_stats(&[edge], StatsRange::Days7);
        assert_eq!(s.totals.count, 1);
        // days_ago(7) is just outside the 7-day window; must be excluded
        let outside = item("out", &days_ago(7), None, Some("cloud"));
        let s2 = compute_usage_stats(&[outside], StatsRange::Days7);
        assert_eq!(s2.totals.count, 0);
    }

    #[test]
    fn engine_grouping_and_sort() {
        let items = vec![
            item("a", &today_str(), None, Some("cloud")),
            item("bb", &today_str(), None, Some("cloud")),
            item("ccc", &today_str(), None, Some("local")),
        ];
        let s = compute_usage_stats(&items, StatsRange::Days7);
        assert_eq!(s.by_engine.len(), 2);
        assert_eq!(s.by_engine[0].engine.as_deref(), Some("cloud")); // 2 > 1
        assert_eq!(s.by_engine[0].count, 2);
        assert_eq!(s.by_engine[0].chars, 3);
        assert_eq!(s.by_engine[1].engine.as_deref(), Some("local"));
        assert_eq!(s.by_engine[1].count, 1);
    }

    #[test]
    fn none_engine_grouped_separately() {
        let items = vec![
            item("a", &today_str(), None, None),
            item("b", &today_str(), None, Some("cloud")),
        ];
        let s = compute_usage_stats(&items, StatsRange::Days7);
        assert_eq!(s.by_engine.len(), 2);
    }

    #[test]
    fn malformed_timestamp_skipped() {
        let bad = item("x", "not-a-date", Some(1), Some("cloud"));
        let s = compute_usage_stats(&[bad], StatsRange::Days7);
        assert_eq!(s.totals.count, 0);
    }

    #[test]
    fn parse_range_known_and_unknown() {
        assert!(matches!(parse_range("today"), Ok(StatsRange::Today)));
        assert!(matches!(parse_range("7d"), Ok(StatsRange::Days7)));
        assert!(matches!(parse_range("30d"), Ok(StatsRange::Days30)));
        assert!(matches!(parse_range("all"), Ok(StatsRange::All)));
        assert!(parse_range("forever").is_err());
    }
}
