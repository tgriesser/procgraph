use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use procgraph::Engine;
use procgraph::config::{Config, Kind};
use procgraph::plan::{self, Plan, Selection};
use procgraph::reload::ConfigSource;
use procgraph::ui;
use std::io::IsTerminal;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "procgraph",
    version,
    about = "Run a dependency graph of processes"
)]
struct Cli {
    /// Path to procgraph.yaml (default: nearest one in this or a parent directory).
    #[arg(short, long, global = true, env = "PROCGRAPH_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run targets and/or tasks (plus everything they depend on).
    Run {
        #[command(flatten)]
        sel: SelectArgs,
        /// Interface: the TUI on a terminal, plain prefixed lines otherwise.
        #[arg(long, value_enum, default_value_t = UiKind::Auto)]
        ui: UiKind,
        /// Also serve the web dashboard.
        #[arg(long)]
        web: bool,
        /// Port for the web dashboard (default: settings.port or 4545; 0 picks a free one).
        #[arg(long)]
        port: Option<u16>,
        /// Don't open the dashboard in a browser (it opens by default with --web or --ui web).
        #[arg(long)]
        no_launch: bool,
    },
    /// List targets and tasks.
    List,
    /// Print the resolved dependency graph, layer by layer.
    Graph {
        #[command(flatten)]
        sel: SelectArgs,
        /// Emit Graphviz DOT instead.
        #[arg(long)]
        dot: bool,
    },
    /// Check the config, every target and every profile.
    Validate,
    /// Open the config editor in the browser (creates the file on first save).
    Edit {
        /// Port to serve on (default: settings.port or 4545, else any free port).
        #[arg(long)]
        port: Option<u16>,
        /// Don't open a browser; just print the URL.
        #[arg(long, alias = "no-open")]
        no_launch: bool,
    },
}

#[derive(Args)]
struct SelectArgs {
    /// Targets, tasks or task groups. Defaults to the `default` target; `run` on a terminal asks.
    names: Vec<String>,
    /// Profile to apply (overrides the target's).
    #[arg(short, long)]
    profile: Option<String>,
    /// Set a variable, e.g. `--set RELOAD_DB=1`. Repeatable.
    #[arg(short = 's', long = "set", value_name = "KEY=VALUE", value_parser = parse_kv)]
    set: Vec<(String, String)>,
}

impl SelectArgs {
    fn selection(&self) -> Selection {
        Selection {
            names: self.names.clone(),
            profile: self.profile.clone(),
            overrides: self.set.clone(),
            all: false,
        }
    }
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum UiKind {
    Auto,
    Tui,
    Plain,
    /// Headless: web dashboard plus plain output.
    Web,
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    s.split_once('=')
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .filter(|(k, _)| !k.is_empty())
        .ok_or_else(|| format!("expected KEY=VALUE, got {s:?}"))
}

fn main() {
    let cli = Cli::parse();
    match real_main(cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("procgraph: {e:#}");
            std::process::exit(2);
        }
    }
}

fn load(cli: &Cli) -> Result<Config> {
    let path = match &cli.config {
        Some(p) => p.clone(),
        None => Config::discover(&std::env::current_dir()?)?,
    };
    Config::load(&path)
}

fn real_main(cli: Cli) -> Result<i32> {
    if let Cmd::Edit { port, no_launch } = &cli.command {
        return tokio::runtime::Runtime::new()?.block_on(edit(&cli, *port, !*no_launch));
    }
    let cfg = load(&cli)?;
    match &cli.command {
        Cmd::Run {
            sel,
            ui,
            web,
            port,
            no_launch,
        } => {
            let mut selection = sel.selection();
            if selection.names.is_empty() && interactive() {
                let default = cfg.raw.targets.contains_key("default").then_some("default");
                match ui::picker::pick(plan::choices(&cfg)?, default)? {
                    Some(name) => {
                        eprintln!("procgraph run {name}");
                        selection.names.push(name);
                    }
                    None => return Ok(130),
                }
            }
            let plan = plan::resolve(&cfg, &selection)?;
            let ui = match ui {
                UiKind::Auto if std::io::stdout().is_terminal() && !ci() => UiKind::Tui,
                UiKind::Auto => UiKind::Plain,
                other => *other,
            };
            let web = *web || ui == UiKind::Web;
            let port_fixed = port.is_some();
            let port = port.unwrap_or(plan.settings.port);
            let source = ConfigSource {
                path: cfg.path.clone(),
                selection,
            };
            let web = WebOptions {
                start: web,
                launch: web && !*no_launch,
                port,
                port_fixed,
            };
            tokio::runtime::Runtime::new()?.block_on(run(plan, source, ui, web))
        }
        Cmd::List => {
            list(&cfg)?;
            Ok(0)
        }
        Cmd::Graph { sel, dot } => {
            let plan = plan::resolve(&cfg, &sel.selection())?;
            if *dot {
                print_dot(&plan);
            } else {
                print_graph(&plan);
            }
            Ok(0)
        }
        Cmd::Validate => validate(&cfg),
        Cmd::Edit { .. } => unreachable!(),
    }
}

fn ci() -> bool {
    std::env::var_os("CI").is_some()
}

/// Whether someone is at the keyboard to answer the picker.
fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && !ci()
}

struct WebOptions {
    /// Serve the dashboard from the start (`--web`); the TUI can also start it later with `w`.
    start: bool,
    launch: bool,
    port: u16,
    port_fixed: bool,
}

async fn run(plan: Plan, source: ConfigSource, ui: UiKind, web: WebOptions) -> Result<i32> {
    let engine = Engine::start(plan)?;
    // The engine is already running on other threads; each UI catches up on what happened
    // before this from the engine's current state.
    let rx = engine.subscribe();
    let state = ui::web::AppState::run(engine.clone(), source.clone());
    let launcher = ui::web::Launcher::new(state, web.port, web.port_fixed);
    let web_url = if web.start {
        let url = launcher.url().await?;
        if web.launch {
            ui::web::open_browser(&url);
        }
        Some(url)
    } else {
        None
    };
    match ui {
        UiKind::Tui => ui::tui::run(engine, rx, web_url, launcher, Some(source)).await,
        _ => ui::plain::run(engine, rx, web_url).await,
    }
}

async fn edit(cli: &Cli, port: Option<u16>, launch: bool) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let path = match &cli.config {
        Some(p) => cwd.join(p),
        None => {
            Config::discover(&cwd).unwrap_or_else(|_| cwd.join(procgraph::config::FILE_NAMES[0]))
        }
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let configured = Config::load(&path)
        .ok()
        .and_then(|c| c.raw.settings.port)
        .unwrap_or(plan::DEFAULT_PORT);
    let state = ui::web::AppState::edit(ConfigSource {
        path: path.clone(),
        selection: Selection::default(),
    });
    let url = match port {
        Some(p) => ui::web::serve(state, p).await?,
        // The default port is often taken by a running `procgraph run --web`.
        None => match ui::web::serve(state.clone(), configured).await {
            Ok(url) => url,
            Err(_) => ui::web::serve(state, 0).await?,
        },
    };
    let note = if path.exists() { "" } else { " (new file)" };
    println!(
        "procgraph editor for {}{note}
  {url}
  ctrl-c to stop",
        path.display()
    );
    if launch {
        ui::web::open_browser(&url);
    }
    tokio::signal::ctrl_c().await?;
    Ok(0)
}

fn list(cfg: &Config) -> Result<()> {
    let raw = &cfg.raw;
    if !raw.targets.is_empty() {
        println!("Targets:");
        let w = raw.targets.keys().map(String::len).max().unwrap_or(0);
        for (name, t) in &raw.targets {
            let t = t.full();
            let profile = t
                .profile
                .as_deref()
                .map(|p| format!(" [profile {p}]"))
                .unwrap_or_default();
            let desc = t
                .description
                .as_deref()
                .map(|d| format!("  {d}"))
                .unwrap_or_default();
            println!("  {name:<w$}  {}{profile}{desc}", t.tasks.join(", "));
        }
        println!();
    }
    let plan = plan::resolve(
        cfg,
        &Selection {
            all: true,
            ..Default::default()
        },
    )?;
    println!("Tasks:");
    let w = plan.tasks.iter().map(|t| t.name.len()).max().unwrap_or(0);
    for t in &plan.tasks {
        let kind = match t.kind {
            Kind::Oneshot => "oneshot",
            Kind::Service => "service",
        };
        let deps: Vec<&str> = t
            .deps
            .iter()
            .map(|&d| plan.tasks[d].name.as_str())
            .collect();
        let deps = if deps.is_empty() {
            String::new()
        } else {
            format!("  ← {}", deps.join(", "))
        };
        let watch = if t.watch.is_some() { " [watch]" } else { "" };
        let desc = t
            .description
            .as_deref()
            .map(|d| format!("  — {d}"))
            .unwrap_or_default();
        println!("  {:<w$}  {kind}{watch}{deps}{desc}", t.name);
    }
    if !raw.profiles.is_empty() {
        println!("\nProfiles:");
        let w = raw.profiles.keys().map(String::len).max().unwrap_or(0);
        for (name, p) in &raw.profiles {
            match &p.description {
                Some(d) => println!("  {name:<w$}  {d}"),
                None => println!("  {name}"),
            }
        }
    }
    Ok(())
}

fn print_graph(plan: &Plan) {
    let profile = plan
        .profile
        .as_deref()
        .map(|p| format!(" (profile {p})"))
        .unwrap_or_default();
    println!("{}{profile}", plan.title);
    for (n, layer) in plan.layers.iter().enumerate() {
        println!("\n  layer {n}");
        for &id in layer {
            let t = &plan.tasks[id];
            let deps: Vec<&str> = t
                .deps
                .iter()
                .map(|&d| plan.tasks[d].name.as_str())
                .collect();
            let mut notes = Vec::new();
            if t.kind == Kind::Service {
                notes.push("service".to_string());
            }
            if t.watch.is_some() {
                notes.push("watch".into());
            }
            if let Some(s) = &t.skip {
                notes.push(format!("skipped: {s}"));
            }
            if !t.autostart {
                notes.push("on demand".into());
            }
            let notes = if notes.is_empty() {
                String::new()
            } else {
                format!("  [{}]", notes.join(", "))
            };
            let deps = if deps.is_empty() {
                String::new()
            } else {
                format!("  ← {}", deps.join(", "))
            };
            println!("    {}{deps}{notes}", t.name);
        }
    }
}

fn print_dot(plan: &Plan) {
    println!("digraph procgraph {{\n  rankdir=LR;\n  node [shape=box, style=rounded];");
    for t in &plan.tasks {
        let style = if t.kind == Kind::Service {
            ", peripheries=2"
        } else {
            ""
        };
        println!("  \"{}\" [label=\"{}\"{style}];", t.name, t.name);
        for &d in &t.deps {
            println!("  \"{}\" -> \"{}\";", plan.tasks[d].name, t.name);
        }
    }
    println!("}}");
}

fn validate(cfg: &Config) -> Result<i32> {
    let (all, problems) = procgraph::validate::validate_config(cfg);
    match all {
        Some(plan) if problems.is_empty() => {
            println!(
                "✓ {} OK: {} tasks, {} targets, {} profiles",
                cfg.path.display(),
                plan.tasks.len(),
                cfg.raw.targets.len(),
                cfg.raw.profiles.len()
            );
            Ok(0)
        }
        None => bail!("{}", problems[0]),
        Some(_) => {
            for p in &problems {
                eprintln!("✗ {p}");
            }
            Ok(1)
        }
    }
}
