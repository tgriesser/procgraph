use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use procgraph::Engine;
use procgraph::config::{Config, Kind};
use procgraph::plan::{self, Plan, Selection};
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
}

#[derive(Args)]
struct SelectArgs {
    /// Targets, tasks or task groups. Defaults to the `default` target.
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
    let cfg = load(&cli)?;
    match &cli.command {
        Cmd::Run { sel, ui, web, port } => {
            let plan = plan::resolve(&cfg, &sel.selection())?;
            let ui = match ui {
                UiKind::Auto
                    if std::io::stdout().is_terminal() && std::env::var_os("CI").is_none() =>
                {
                    UiKind::Tui
                }
                UiKind::Auto => UiKind::Plain,
                other => *other,
            };
            let web = *web || ui == UiKind::Web;
            let port = port.unwrap_or(plan.settings.port);
            tokio::runtime::Runtime::new()?.block_on(run(plan, ui, web, port))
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
    }
}

async fn run(plan: Plan, ui: UiKind, web: bool, port: u16) -> Result<i32> {
    let engine = Engine::start(plan)?;
    // Subscribe before anything awaits so no early events are missed.
    let rx = engine.subscribe();
    let web_url = if web {
        Some(ui::web::serve(engine.clone(), port).await?)
    } else {
        None
    };
    match ui {
        UiKind::Tui => ui::tui::run(engine, rx, web_url).await,
        _ => ui::plain::run(engine, rx, web_url).await,
    }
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
        println!(
            "\nProfiles: {}",
            raw.profiles.keys().cloned().collect::<Vec<_>>().join(", ")
        );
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
    let mut problems = Vec::new();
    let all = Selection {
        all: true,
        ..Default::default()
    };
    let n = match plan::resolve(cfg, &all) {
        Ok(p) => p.tasks.len(),
        Err(e) => bail!("{e:#}"),
    };
    for profile in cfg.raw.profiles.keys() {
        let sel = Selection {
            profile: Some(profile.clone()),
            ..all.clone()
        };
        if let Err(e) = plan::resolve(cfg, &sel) {
            problems.push(format!("profile `{profile}`: {e:#}"));
        }
    }
    for target in cfg.raw.targets.keys() {
        let sel = Selection {
            names: vec![target.clone()],
            ..Default::default()
        };
        if let Err(e) = plan::resolve(cfg, &sel) {
            problems.push(format!("target `{target}`: {e:#}"));
        }
    }
    if problems.is_empty() {
        println!(
            "✓ {} OK: {n} tasks, {} targets, {} profiles",
            cfg.path.display(),
            cfg.raw.targets.len(),
            cfg.raw.profiles.len()
        );
        Ok(0)
    } else {
        for p in &problems {
            eprintln!("✗ {p}");
        }
        Ok(1)
    }
}
