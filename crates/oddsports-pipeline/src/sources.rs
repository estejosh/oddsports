//! Stage 1 — sources. Odds, lines, schedules. No AI here.
//! Reads an Odds-API-shaped feed from ODDS_API_BASE / ODDS_API_KEY (see
//! docs/DATA_SOURCES.md for terms and attribution). Any feed that returns the
//! same JSON shape can be pointed at; nothing here names or favours a book.
//!
//! Free-tier plan (500 credits/month). Each run:
//!   1. `/sports` and `/events` (both free): keep in-season leagues that have
//!      a game in the next 24h.
//!   2. Odds only for those leagues, one credit per market per region
//!      (regions=us). Highest-volume leagues first; the lowest-volume ones are
//!      dropped when credits are short. Never spend the 10% monthly reserve.
//!   3. Every response carries x-requests-remaining / x-requests-used; both
//!      are logged, and the reserve is read from them, not hard-coded.

use anyhow::{bail, Result};
use chrono::{DateTime, Duration, Utc};
use oddsports_shared::{BookLine, Game, Sport};
use serde::Deserialize;
use std::collections::HashSet;
use std::env;

#[derive(Deserialize)]
struct ApiEvent {
    id: String,
    home_team: String,
    away_team: String,
    commence_time: String,
    #[serde(default)]
    bookmakers: Vec<ApiBookmaker>,
}

#[derive(Deserialize)]
struct ApiBookmaker {
    key: String,
    #[serde(default)]
    markets: Vec<ApiMarket>,
}

#[derive(Deserialize)]
struct ApiMarket {
    key: String,
    #[serde(default)]
    outcomes: Vec<ApiOutcome>,
}

#[derive(Deserialize)]
struct ApiOutcome {
    name: String,
    price: f64,
    point: Option<f64>,
}

#[derive(Deserialize)]
struct ApiSport {
    key: String,
    active: bool,
}

#[derive(Deserialize)]
struct ApiEventTime {
    commence_time: String,
}

/// Monthly credit counters as the feed reports them on every call.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub remaining: u32,
    pub total: u32,
}

impl Budget {
    /// 10% of the monthly allowance is kept back and never spent.
    pub fn reserve(&self) -> u32 {
        self.total / 10
    }

    pub fn spendable(&self) -> u32 {
        self.remaining.saturating_sub(self.reserve())
    }

    pub fn low(&self) -> bool {
        self.remaining <= self.reserve()
    }
}

fn feed() -> Option<(String, String)> {
    let (Ok(base), Ok(key)) = (env::var("ODDS_API_BASE"), env::var("ODDS_API_KEY")) else {
        return None;
    };
    Some((base, key))
}

/// Read the credit counters off a response and log them. None if the headers are absent.
pub fn read_budget(res: &reqwest::Response, call: &str) -> Option<Budget> {
    let num =
        |name: &str| -> Option<u32> { res.headers().get(name)?.to_str().ok()?.trim().parse().ok() };
    let remaining = num("x-requests-remaining")?;
    let used = num("x-requests-used")?;
    let b = Budget {
        remaining,
        total: remaining + used,
    };
    tracing::info!(
        call,
        remaining,
        used,
        reserve = b.reserve(),
        "odds-api credits"
    );
    Some(b)
}

/// Credits one odds call costs: one per market per region (regions=us).
pub fn credit_cost(sport: Sport) -> u32 {
    sport.markets().split(',').count() as u32
}

/// Which leagues to call, highest volume (games in the window) first, within
/// `spendable` credits. Strict priority: the first league that does not fit
/// ends the list, so the lowest-volume leagues are always the ones dropped.
pub fn plan_run(mut candidates: Vec<(Sport, usize)>, spendable: u32) -> (Vec<Planned>, Vec<Sport>) {
    candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.odds_api_key().cmp(b.0.odds_api_key()))
    });
    let mut left = spendable;
    let mut take = Vec::new();
    let mut dropped = Vec::new();
    for (sport, games_24h) in candidates {
        let credits = credit_cost(sport);
        if dropped.is_empty() && credits <= left {
            left -= credits;
            take.push(Planned {
                sport,
                games_24h,
                credits,
            });
        } else {
            dropped.push(sport);
        }
    }
    (take, dropped)
}

#[derive(Debug, Clone)]
pub struct Planned {
    pub sport: Sport,
    pub games_24h: usize,
    pub credits: u32,
}

pub struct Plan {
    pub budget: Budget,
    /// Credits this run may spend: the monthly target spread over the runs.
    pub allowance: u32,
    pub take: Vec<Planned>,
    pub dropped: Vec<Sport>,
}

/// Runs per day: the daily generation pass plus snapshot runs
/// (ODDS_SNAPSHOT_RUNS_PER_DAY, default 1). Used only for the monthly projection.
fn runs_per_day() -> u32 {
    1 + env::var("ODDS_SNAPSHOT_RUNS_PER_DAY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub fn projected_monthly(per_run: u32, runs_per_day: u32) -> u32 {
    per_run * runs_per_day * 30
}

/// Credits the month is allowed to cost (ODDS_MONTHLY_TARGET, default 400 of
/// the free tier's 500). The gap to 500 is headroom on top of the 10% reserve.
fn monthly_target() -> u32 {
    env::var("ODDS_MONTHLY_TARGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400)
}

/// Credits one run may spend if the month is to land inside the target.
/// This, not the monthly remainder, is what bounds a run: spending every
/// spendable credit on day one would blow the target by mid-month.
pub fn per_run_allowance(monthly_target: u32, runs_per_day: u32) -> u32 {
    monthly_target / (runs_per_day.max(1) * 30)
}

fn starts_within_day(iso: &str) -> bool {
    let Ok(t) = DateTime::parse_from_rfc3339(iso) else {
        return false;
    };
    let now = Utc::now();
    let t = t.with_timezone(&Utc);
    t >= now && t <= now + Duration::hours(24)
}

/// Free: the in-season league keys and the credit counters. Spends nothing.
async fn sports_list(
    client: &reqwest::Client,
    base: &str,
    key: &str,
) -> Result<(HashSet<String>, Option<Budget>)> {
    let res = client
        .get(format!("{base}/sports?apiKey={key}"))
        .send()
        .await?;
    let budget = read_budget(&res, "sports");
    if !res.status().is_success() {
        bail!("sports list failed: {}", res.status());
    }
    let active = res
        .json::<Vec<ApiSport>>()
        .await?
        .into_iter()
        .filter(|s| s.active)
        .map(|s| s.key)
        .collect();
    Ok((active, budget))
}

/// Free calls only (/sports, /events): the leagues to call this run and the credit counters.
pub async fn plan_slate(
    client: &reqwest::Client,
    base: &str,
    key: &str,
    sports: &[Sport],
) -> Result<Plan> {
    let (active, budget) = sports_list(client, base, key).await?;
    // No headers means no knowledge of the month's credits, so nothing is
    // spendable this run. Guessing high is how a free tier reaches zero.
    let mut budget = budget.unwrap_or(Budget {
        remaining: 0,
        total: 0,
    });
    let mut candidates = Vec::new();
    for sport in sports {
        let k = sport.odds_api_key();
        if !active.contains(k) {
            continue;
        }
        let res = client
            .get(format!("{base}/sports/{k}/events?apiKey={key}"))
            .send()
            .await?;
        if let Some(b) = read_budget(&res, "events") {
            budget = b;
        }
        if !res.status().is_success() {
            tracing::warn!(sport = ?sport, status = %res.status(), "events skipped");
            continue;
        }
        let events: Vec<ApiEventTime> = res.json().await?;
        let games = events
            .iter()
            .filter(|e| starts_within_day(&e.commence_time))
            .count();
        if games > 0 {
            candidates.push((*sport, games));
        }
    }
    let allowance = per_run_allowance(monthly_target(), runs_per_day());
    let (take, dropped) = plan_run(candidates, budget.spendable().min(allowance));
    Ok(Plan {
        budget,
        allowance,
        take,
        dropped,
    })
}

pub async fn fetch_games(sports: &[Sport]) -> Result<Vec<Game>> {
    let Some((base, key)) = feed() else {
        tracing::warn!("ODDS_API_* not configured — returning empty slate");
        return Ok(vec![]);
    };

    let client = reqwest::Client::new();
    let plan = plan_slate(&client, &base, &key, sports).await?;
    let mut budget = plan.budget;
    let mut games = Vec::new();

    for p in &plan.take {
        // Re-check against the live counter: another run may have spent credits since the plan.
        if budget.spendable() < p.credits {
            tracing::warn!(sport = ?p.sport, "no spendable credits left — skipping league");
            continue;
        }
        let url = format!(
            "{base}/sports/{}/odds?regions=us&markets={}&oddsFormat=american&apiKey={key}",
            p.sport.odds_api_key(),
            p.sport.markets()
        );
        // Debit locally BEFORE the call. A response without credit headers
        // then leaves a conservative counter behind, never a stale one.
        budget.remaining = budget.remaining.saturating_sub(p.credits);
        let res = client.get(&url).send().await?;
        if let Some(b) = read_budget(&res, "odds") {
            budget = b;
        }
        if !res.status().is_success() {
            tracing::warn!(sport = ?p.sport, status = %res.status(), "skipping sport");
            continue;
        }
        let events: Vec<ApiEvent> = res.json().await?;
        games.extend(events.into_iter().map(|ev| normalize(p.sport, ev)));
    }

    tracing::info!(
        games = games.len(),
        leagues = plan.take.len(),
        dropped = ?plan.dropped,
        remaining = budget.remaining,
        "odds fetched"
    );
    if budget.low() {
        alert(&format!(
            "odds-api credits low: {} remaining, {} reserved. Odds calls stop at the reserve.",
            budget.remaining,
            budget.reserve()
        ))
        .await;
    }
    Ok(games)
}

/// Free: the current credit counters. None when no feed is configured.
pub async fn budget_now() -> Result<Option<Budget>> {
    let Some((base, key)) = feed() else {
        return Ok(None);
    };
    let (_, budget) = sports_list(&reqwest::Client::new(), &base, &key).await?;
    Ok(budget)
}

/// `plan` subcommand: free calls only. Logs the leagues and credits a run would
/// spend, and the monthly projection. Spends no odds credits.
pub async fn dry_run() -> Result<()> {
    let Some((base, key)) = feed() else {
        bail!("ODDS_API_BASE / ODDS_API_KEY not set — cannot plan");
    };
    let client = reqwest::Client::new();
    let plan = plan_slate(&client, &base, &key, Sport::LAUNCH).await?;
    for p in &plan.take {
        println!(
            "call   {:<28} games_24h={:<3} credits={}",
            p.sport.odds_api_key(),
            p.games_24h,
            p.credits
        );
    }
    for s in &plan.dropped {
        println!("drop   {:<28} (over spendable credits)", s.odds_api_key());
    }
    let per_run: u32 = plan.take.iter().map(|p| p.credits).sum();
    let runs = runs_per_day();
    println!(
        "budget: remaining={} total={} reserve={} spendable={} allowance/run={}",
        plan.budget.remaining,
        plan.budget.total,
        plan.budget.reserve(),
        plan.budget.spendable(),
        plan.allowance
    );
    let projected = projected_monthly(per_run, runs);
    let target = monthly_target();
    println!(
        "per run: {per_run} credits; {runs} runs/day x 30 = projected {projected} credits/month (target {target})"
    );
    if projected > target {
        alert(&format!(
            "odds-api plan projects {projected} credits/month, over the {target} target"
        ))
        .await;
    }
    Ok(())
}

/// Channel alert: always logged; POSTed to ALERT_WEBHOOK_URL when set.
pub async fn alert(text: &str) {
    tracing::error!(alert = text, "oddsports alert");
    let Ok(url) = env::var("ALERT_WEBHOOK_URL") else {
        return;
    };
    let sent = reqwest::Client::new()
        .post(url)
        .json(&serde_json::json!({ "text": text }))
        .send()
        .await;
    if let Err(e) = sent {
        tracing::warn!(error = %e, "alert not delivered");
    }
}

fn normalize(sport: Sport, ev: ApiEvent) -> Game {
    let now = Utc::now().to_rfc3339();
    let mut spread = Vec::new();
    let mut moneyline = Vec::new();
    let mut total = Vec::new();

    for bm in &ev.bookmakers {
        for market in &bm.markets {
            for o in &market.outcomes {
                // Keep ONE perspective per market so medians are meaningful:
                // spreads = home-team line only; totals = the Over only.
                let dest = match market.key.as_str() {
                    "spreads" if o.name == ev.home_team => &mut spread,
                    "totals" if o.name == "Over" => &mut total,
                    "h2h" => &mut moneyline,
                    _ => continue,
                };
                dest.push(BookLine {
                    book: bm.key.clone(),
                    american_odds: o.price as i32,
                    line: o.point,
                    outcome: Some(o.name.clone()),
                    fetched_at: now.clone(),
                });
            }
        }
    }

    Game {
        id: ev.id,
        sport,
        home: ev.home_team,
        away: ev.away_team,
        starts_at: ev.commence_time,
        spread_lines: spread,
        moneyline_lines: moneyline,
        total_lines: total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_is_ten_percent_and_never_spent() {
        let b = Budget {
            remaining: 60,
            total: 500,
        };
        assert_eq!((b.reserve(), b.spendable(), b.low()), (50, 10, false));
        let at_reserve = Budget {
            remaining: 50,
            total: 500,
        };
        assert_eq!((at_reserve.spendable(), at_reserve.low()), (0, true));
    }

    #[test]
    fn drops_lowest_volume_first() {
        // NBA 2cr (9 games), NFL 2cr (5), MLS 1cr (3), WNBA 1cr (1); 3 spendable.
        let c = vec![
            (Sport::Mls, 3),
            (Sport::Nba, 9),
            (Sport::Nfl, 5),
            (Sport::Wnba, 1),
        ];
        let (take, dropped) = plan_run(c, 3);
        let taken: Vec<Sport> = take.iter().map(|p| p.sport).collect();
        // NFL does not fit after NBA, so MLS (which would fit) is dropped too.
        assert_eq!(taken, vec![Sport::Nba]);
        assert_eq!(dropped, vec![Sport::Nfl, Sport::Mls, Sport::Wnba]);
    }

    #[test]
    fn plan_never_exceeds_spendable() {
        let c = vec![
            (Sport::Nfl, 5),
            (Sport::Nba, 9),
            (Sport::Mls, 3),
            (Sport::Wnba, 1),
        ];
        let (take, _) = plan_run(c, 5);
        assert!(take.iter().map(|p| p.credits).sum::<u32>() <= 5);
    }

    #[test]
    fn spreads_only_for_nfl_nba_nhl() {
        assert_eq!(Sport::Nfl.markets(), "h2h,spreads");
        assert_eq!(Sport::Nhl.markets(), "h2h,spreads");
        assert_eq!(credit_cost(Sport::Nba), 2);
        assert_eq!(Sport::Ncaaf.markets(), "h2h");
        assert_eq!(credit_cost(Sport::Mls), 1);
    }

    #[test]
    fn window_is_next_24_hours_only() {
        let soon = (Utc::now() + Duration::hours(1)).to_rfc3339();
        let later = (Utc::now() + Duration::hours(30)).to_rfc3339();
        let past = (Utc::now() - Duration::hours(1)).to_rfc3339();
        assert!(starts_within_day(&soon));
        assert!(!starts_within_day(&later));
        assert!(!starts_within_day(&past));
        assert!(!starts_within_day("not a time"));
    }

    #[test]
    fn projection_is_per_run_times_runs_times_30() {
        assert_eq!(projected_monthly(5, 2), 300);
    }

    #[test]
    fn allowance_spreads_the_monthly_target_over_the_runs() {
        assert_eq!(per_run_allowance(400, 1), 13);
        assert_eq!(per_run_allowance(400, 2), 6);
        // Never divides by zero.
        assert_eq!(per_run_allowance(400, 0), 13);
    }

    /// The projection the hand-in quotes. A full mid-December slate — NBA and
    /// NHL nightly, college hoops, the five European leagues, NFL on game days
    /// — planned against the default allowance must stay inside 400/month.
    #[test]
    fn december_slate_projects_inside_the_monthly_target() {
        let slate = vec![
            (Sport::Ncaab, 20),
            (Sport::Nba, 9),
            (Sport::Nhl, 8),
            (Sport::SoccerEpl, 5),
            (Sport::SoccerUcl, 4),
            (Sport::LaLiga, 4),
            (Sport::Nfl, 3),
            (Sport::Bundesliga, 3),
            (Sport::SerieA, 3),
            (Sport::Ligue1, 2),
            (Sport::Ncaaf, 2),
        ];
        let runs = 1;
        let allowance = per_run_allowance(400, runs);
        let (take, _dropped) = plan_run(slate, allowance);
        let per_run: u32 = take.iter().map(|p| p.credits).sum();
        assert!(per_run <= allowance, "{per_run} > {allowance}");
        let projected = projected_monthly(per_run, runs);
        assert!(projected <= 400, "projected {projected} credits/month");
        assert_eq!((take.len(), per_run, projected), (10, 13, 390));
    }

    #[test]
    fn unknown_credits_mean_nothing_is_spendable() {
        // sports_list returning no headers lands here: never spend on a guess.
        let blind = Budget {
            remaining: 0,
            total: 0,
        };
        assert_eq!(blind.spendable(), 0);
        assert!(blind.low());
        assert!(plan_run(vec![(Sport::Nba, 9)], blind.spendable())
            .0
            .is_empty());
    }

    /// Minimal local HTTP/1.1 server (no mocking crate needed): answers
    /// `/sports` and `/sports/<key>/events` with canned JSON and the
    /// x-requests-* headers real odds-API responses carry. Runs `plan_slate`
    /// against it so the free-tier dry-run path (two real HTTP round trips,
    /// header parsing, league selection) is exercised without a live key.
    fn spawn_mock_feed(routes: Vec<(&'static str, String, u32, u32)>) -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = [0u8; 2048];
                let n = match stream.read(&mut buf) {
                    Ok(n) if n > 0 => n,
                    _ => continue,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("");
                let hit = routes.iter().find(|(prefix, ..)| path.starts_with(prefix));
                let resp = match hit {
                    Some((_, body, remaining, used)) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nx-requests-remaining: {remaining}\r\nx-requests-used: {used}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    ),
                    None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
                };
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn plan_slate_reads_live_headers_and_picks_leagues_within_target() {
        let soon = (Utc::now() + Duration::hours(1)).to_rfc3339();
        let base = spawn_mock_feed(vec![
            (
                "/sports?",
                serde_json::json!([
                    {"key": "basketball_nba", "active": true},
                    {"key": "americanfootball_nfl", "active": true},
                ])
                .to_string(),
                450,
                50,
            ),
            (
                "/sports/basketball_nba/events",
                serde_json::json!([
                    {"commence_time": soon}, {"commence_time": soon}
                ])
                .to_string(),
                449,
                51,
            ),
            (
                "/sports/americanfootball_nfl/events",
                serde_json::json!([{"commence_time": soon}]).to_string(),
                448,
                52,
            ),
        ]);
        let client = reqwest::Client::new();
        let plan = plan_slate(&client, &base, "testkey", &[Sport::Nba, Sport::Nfl])
            .await
            .unwrap();
        // Live headers from the LAST call (/events for NFL) drove the budget,
        // not the first /sports response — proves /events headers are read too.
        assert_eq!((plan.budget.remaining, plan.budget.total), (448, 500));
        assert_eq!(plan.budget.reserve(), 50);
        let taken: Vec<Sport> = plan.take.iter().map(|p| p.sport).collect();
        assert_eq!(taken, vec![Sport::Nba, Sport::Nfl]);
        let per_run: u32 = plan.take.iter().map(|p| p.credits).sum();
        assert!(projected_monthly(per_run, 1) <= 400);
    }
}
