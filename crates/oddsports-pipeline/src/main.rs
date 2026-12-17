use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok(); // load .env if present; real env vars win
    tracing_subscriber::fmt::init();
    match std::env::args().nth(1).as_deref() {
        // `oddsports-pipeline snapshot` — every 15–30 min via timer (steam + CLV data).
        Some("snapshot") => match oddsports_pipeline::run_snapshot().await {
            Ok(rows) => println!("snapshot: {rows} line rows saved"),
            Err(e) => {
                oddsports_pipeline::sources::alert(&format!("oddsports snapshot failed: {e}"))
                    .await;
                return Err(e);
            }
        },
        // `oddsports-pipeline plan` — free calls only: which leagues a run would
        // pull odds for, the credits it spends, and the monthly projection.
        Some("plan") => oddsports_pipeline::sources::dry_run().await?,
        // `oddsports-pipeline grade` — grading catch-up only; no slate
        // generation, no AI spend. Safe to run any time.
        Some("grade") => {
            let db = oddsports_pipeline::store::open_db()?;
            let today = oddsports_pipeline::today().format("%Y-%m-%d").to_string();
            let dates = oddsports_pipeline::run_grading(&db, &today).await?;
            println!("graded catch-up over {} slate date(s)", dates.len());
        }
        // `oddsports-pipeline scrub-promo [--dry-run]` - remove legacy sportsbook
        // promo text from stored slates and reveal bodies. Backs up first.
        Some("scrub-promo") => {
            let dry = std::env::args().any(|a| a == "--dry-run");
            let mut db = oddsports_pipeline::store::open_db()?;
            if !dry {
                let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
                let path = std::env::var("DATABASE_PATH")
                    .unwrap_or_else(|_| "./data/oddsports.sqlite".into());
                let backup = format!("{path}.pre-scrub-{stamp}");
                oddsports_pipeline::maintenance::backup_to(&db, &backup)?;
                println!("backup written: {backup}");
            }
            let r = oddsports_pipeline::maintenance::scrub_stored_promo(&mut db, dry)?;
            println!(
                "{}: {} slate(s) / {} pick body(ies) / {} graded reveal(s) {}",
                if dry { "dry run" } else { "scrubbed" },
                r.slates_changed,
                r.bodies_changed,
                r.graded_changed,
                if dry { "would change" } else { "changed" }
            );
        }
        // Default: full daily generation pass.
        _ => {
            let slate = match oddsports_pipeline::run_daily_pipeline(oddsports_pipeline::today())
                .await
            {
                Ok(s) => s,
                Err(e) => {
                    oddsports_pipeline::sources::alert(&format!("oddsports daily run failed: {e}"))
                        .await;
                    return Err(e);
                }
            };
            println!(
                "slate {}: {} blocks, ${:.4} AI cost ({} in / {} out tokens)",
                slate.date,
                slate.picks.len(),
                slate.generation.cost_usd,
                slate.generation.input_tokens,
                slate.generation.output_tokens
            );
        }
    }
    Ok(())
}
