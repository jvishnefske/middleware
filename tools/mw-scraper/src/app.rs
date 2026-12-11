//! The `mw-scraper` command as a callable library: argument parsing and
//! command dispatch behind [`cli_main`], so the multicall binary and the
//! thin `src/main.rs` shim run the same code.

use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use crate::evaluate::Criteria;
use crate::pipeline::{self, QuerySpec};
use crate::source::{SearchEngine, SourceSpec, UrlFilter};
use crate::{Browser, BrowserConfig, Verdict};

/// Finds pages on the web with Selenium and Chromium.
///
/// Output is JSON lines on stdout; progress and errors go to stderr.
#[derive(Parser)]
#[command(name = "mw-scraper", version)]
struct Cli {
    #[command(flatten)]
    browser: BrowserArgs,

    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct BrowserArgs {
    /// A WebDriver server already running, e.g. http://127.0.0.1:9515.
    /// Unset: chromedriver is started for this run.
    #[arg(long, env = "MW_SCRAPER_WEBDRIVER")]
    webdriver_url: Option<String>,

    /// The chromedriver executable (used when --webdriver-url is unset).
    #[arg(long, env = "MW_SCRAPER_CHROMEDRIVER", default_value = "chromedriver")]
    chromedriver: String,

    /// The Chromium binary to drive. Unset lets chromedriver find one.
    #[arg(long, env = "MW_SCRAPER_CHROMIUM")]
    chromium: Option<String>,

    /// Show the browser window instead of running headless.
    #[arg(long)]
    headed: bool,

    /// Seconds a navigation may take.
    #[arg(long, default_value_t = 30)]
    page_timeout: u64,

    /// Extra Chromium switch, repeatable, e.g. --chromium-arg=--no-sandbox.
    #[arg(long = "chromium-arg", allow_hyphen_values = true)]
    chromium_args: Vec<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Stage 1: query Bing and print the candidate URLs.
    Search {
        /// The search query.
        query: String,
        /// JSON file with a UrlFilter to narrow the results.
        #[arg(long)]
        filter: Option<PathBuf>,
    },

    /// Stage 1: print the candidate URLs of a query spec's sources.
    Urls {
        /// Query spec (JSON): sources and filter are used.
        #[arg(long)]
        spec: PathBuf,
    },

    /// Stage 2: load one URL and judge it against criteria (JSON).
    Evaluate {
        #[arg(long)]
        url: String,
        /// JSON file with the Criteria.
        #[arg(long)]
        criteria: PathBuf,
    },

    /// Both stages: find candidates from a query spec, then evaluate them.
    Run {
        /// Query spec (JSON).
        #[arg(long)]
        spec: PathBuf,
        /// Print only the accepted pages.
        #[arg(long)]
        accepted_only: bool,
    },
}

#[derive(Serialize)]
struct Evaluated<'a> {
    url: &'a str,
    title: &'a str,
    verdict: &'a Verdict,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Box<dyn std::error::Error>> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn print_json<T: Serialize>(value: &T) -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn browser_config(args: &BrowserArgs) -> BrowserConfig {
    BrowserConfig {
        webdriver_url: args.webdriver_url.clone(),
        chromedriver: args.chromedriver.clone(),
        chromium: args.chromium.clone(),
        headless: !args.headed,
        page_load_timeout_secs: args.page_timeout,
        user_agent: None,
        chromium_args: args.chromium_args.clone(),
    }
}

async fn dispatch(browser: &Browser, command: Command) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Search { query, filter } => {
            let filter: UrlFilter = match filter {
                Some(path) => read_json(&path)?,
                None => UrlFilter::default(),
            };
            let sources = [SourceSpec::Search {
                query,
                engine: SearchEngine::bing(),
            }];
            for candidate in pipeline::find_urls(browser, &sources, &filter).await? {
                print_json(&candidate)?;
            }
        }
        Command::Urls { spec } => {
            let spec: QuerySpec = read_json(&spec)?;
            for candidate in pipeline::find_urls(browser, &spec.sources, &spec.filter).await? {
                print_json(&candidate)?;
            }
        }
        Command::Evaluate { url, criteria } => {
            let criteria: Criteria = read_json(&criteria)?;
            let (page, verdict) = pipeline::evaluate_url(browser, &url, &criteria).await?;
            print_json(&Evaluated {
                url: &page.url,
                title: &page.title,
                verdict: &verdict,
            })?;
        }
        Command::Run {
            spec,
            accepted_only,
        } => {
            let spec: QuerySpec = read_json(&spec)?;
            let findings = pipeline::run(browser, &spec, &spec.criteria).await?;
            for finding in findings {
                let accepted = finding.verdict.as_ref().is_some_and(|v| v.accepted);
                if accepted_only && !accepted {
                    continue;
                }
                print_json(&finding)?;
            }
        }
    }
    Ok(())
}

/// Runs `mw-scraper` with `args`, the arguments after the program name,
/// and returns its exit code.
///
/// Parsing uses clap's `parse_from` with `mw-scraper` as argv0, so
/// `--help` and usage errors name the program; on those paths clap calls
/// `std::process::exit` and this function does not return. The Tokio
/// runtime `#[tokio::main]` would build is constructed here, so a sync
/// caller (the multicall binary) needs none of its own.
pub fn cli_main(args: Vec<String>) -> std::process::ExitCode {
    let cli = Cli::parse_from(std::iter::once("mw-scraper".to_owned()).chain(args));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime");
    runtime.block_on(async_main(cli))
}

async fn async_main(cli: Cli) -> std::process::ExitCode {
    let config = browser_config(&cli.browser);

    let browser = match Browser::start(&config).await {
        Ok(browser) => browser,
        Err(err) => {
            eprintln!("mw-scraper: cannot start Chromium: {err}");
            return std::process::ExitCode::FAILURE;
        }
    };

    let result = dispatch(&browser, cli.command).await;
    let quit = browser.quit().await;
    match (result, quit) {
        (Err(err), _) => {
            eprintln!("mw-scraper: {err}");
            std::process::ExitCode::FAILURE
        }
        (Ok(()), Err(err)) => {
            eprintln!("mw-scraper: closing the session: {err}");
            std::process::ExitCode::FAILURE
        }
        (Ok(()), Ok(())) => std::process::ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("mw-scraper").chain(args.iter().copied()))
    }

    #[test]
    fn search_parses_with_browser_defaults() {
        let cli = parse(&["search", "imxrt1052 reference manual"]).unwrap();
        match cli.command {
            Command::Search { query, filter } => {
                assert_eq!(query, "imxrt1052 reference manual");
                assert!(filter.is_none());
            }
            _ => panic!("expected the search command"),
        }
        assert_eq!(cli.browser.chromedriver, "chromedriver");
        assert_eq!(cli.browser.page_timeout, 30);
        assert!(!cli.browser.headed);
        assert!(cli.browser.chromium_args.is_empty());
    }

    #[test]
    fn run_takes_a_spec_and_accepted_only() {
        let cli = parse(&[
            "--headed",
            "--page-timeout",
            "5",
            "--chromium-arg=--no-sandbox",
            "run",
            "--spec",
            "q.json",
            "--accepted-only",
        ])
        .unwrap();
        match cli.command {
            Command::Run {
                spec,
                accepted_only,
            } => {
                assert_eq!(spec, PathBuf::from("q.json"));
                assert!(accepted_only);
            }
            _ => panic!("expected the run command"),
        }
        assert!(cli.browser.headed);
        assert_eq!(cli.browser.page_timeout, 5);
        assert_eq!(cli.browser.chromium_args, ["--no-sandbox"]);
    }

    #[test]
    fn a_subcommand_is_required_and_bad_args_are_refused() {
        assert!(parse(&[]).is_err());
        assert!(
            parse(&["evaluate", "--url", "https://x"]).is_err(),
            "--criteria missing"
        );
        assert!(parse(&["urls"]).is_err(), "--spec missing");
        assert!(parse(&["--no-such-flag", "urls", "--spec", "q.json"]).is_err());
    }

    #[test]
    fn help_names_the_program() {
        let err = match parse(&["--help"]) {
            Ok(_) => panic!("--help must surface as a DisplayHelp error"),
            Err(e) => e,
        };
        assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
        assert!(err.to_string().contains("mw-scraper"));
    }

    #[test]
    fn browser_config_maps_every_field() {
        let cli = parse(&["search", "q"]).unwrap();
        let config = browser_config(&cli.browser);
        assert!(config.headless, "headless unless --headed");
        assert_eq!(config.chromedriver, "chromedriver");
        assert_eq!(config.page_load_timeout_secs, 30);
        assert!(config.webdriver_url.is_none());
        assert!(config.chromium.is_none());
        assert!(config.user_agent.is_none());
        assert!(config.chromium_args.is_empty());
    }

    #[test]
    fn read_json_reports_the_path_on_both_error_kinds() {
        let missing = Path::new("/nonexistent/mw-scraper-test.json");
        let err = read_json::<UrlFilter>(missing).unwrap_err().to_string();
        assert!(err.contains("/nonexistent/mw-scraper-test.json"), "{err}");

        let dir = std::env::temp_dir().join(format!("mw-scraper-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.json");
        std::fs::write(&bad, b"not json").unwrap();
        let err = read_json::<UrlFilter>(&bad).unwrap_err().to_string();
        assert!(err.contains("bad.json"), "{err}");

        let good = dir.join("good.json");
        std::fs::write(&good, b"{}").unwrap();
        read_json::<UrlFilter>(&good).expect("an empty object is a valid UrlFilter");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
