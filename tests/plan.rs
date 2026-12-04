use procgraph::{Config, Selection, plan};
use std::collections::HashMap;
use std::path::PathBuf;

fn cfg(yaml: &str) -> (tempfile::TempDir, Config) {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let cfg = Config::from_str(yaml, base.join("procgraph.yaml"), base).unwrap();
    (dir, cfg)
}

fn resolve(c: &Config, names: &[&str]) -> anyhow::Result<procgraph::Plan> {
    let sel = Selection {
        names: names.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    plan::resolve_with_env(
        c,
        &sel,
        &HashMap::from([("HOME".to_string(), "/home/me".to_string())]),
    )
}

fn names(p: &procgraph::Plan, ids: &[usize]) -> Vec<String> {
    ids.iter().map(|&i| p.tasks[i].name.clone()).collect()
}

const WEBAPP: &str = r#"
env:
  BUILD_DIR: .build
  NODE_ENV: development
profiles:
  test:
    env: { BUILD_DIR: .build-test, NODE_ENV: test }
  e2e: {}
tasks:
  clean: { cmd: rm -rf $BUILD_DIR }
  compile:
    matrix: { pkg: [server, common] }
    kind: service
    cmd: tsc -p ${pkg} --outDir $BUILD_DIR/${pkg} --watch
    ready_on: "Found 0 errors"
    depends_on: clean
    watch: { paths: "src/${pkg}/**", ignore: "**/*.test.ts" }
  link:
    cmd: ./link.sh
    depends_on: compile
  reset-db: { cmd: ./reset-db }
  migrate:
    cmd: migrate up
    retry: { before: reset-db }
  fixtures:
    cmd: load-fixtures
    when: { profile: e2e }
  server:
    kind: service
    cmd: node $BUILD_DIR/server/index.js
    env: { PORT: "${PORT:-3000}", LOG: "${HOME}/log" }
    depends_on: [link, migrate, fixtures]
  cdn:
    cmd: upload
    when: { env_set: CDN_URL }
    depends_on: link
targets:
  dev:
    tasks: [server, cdn]
    ready_message: "Open http://localhost:${PORT:-3000}"
  e2e:
    profile: e2e
    tasks: [dev]
  test:
    profile: test
    tasks: [server]
"#;

#[test]
fn matrix_groups_layers_and_on_demand_tasks() {
    let (_d, c) = cfg(WEBAPP);
    let p = resolve(&c, &["dev"]).unwrap();
    let link = p.task_by_name("link").unwrap();
    assert_eq!(names(&p, &link.deps), ["compile:server", "compile:common"]);
    let compile = p.task_by_name("compile:server").unwrap();
    assert_eq!(compile.group.as_deref(), Some("compile"));
    assert_eq!(
        compile.cmd, "tsc -p server --outDir $BUILD_DIR/server --watch",
        "only matrix vars are substituted in cmd"
    );
    assert_eq!(
        compile.watch.as_ref().unwrap().paths,
        [c.base_dir.join("src/server/**").to_string_lossy()]
    );
    assert_eq!(compile.layer, 1);
    assert_eq!(p.task_by_name("server").unwrap().layer, 3);

    let reset = p.task_by_name("reset-db").unwrap();
    assert!(
        !reset.autostart,
        "retry.before tasks are included but only run on demand"
    );
    assert_eq!(
        p.task_by_name("migrate")
            .unwrap()
            .retry
            .as_ref()
            .unwrap()
            .before,
        Some(reset.id)
    );
    assert!(
        p.task_by_name("fixtures")
            .unwrap()
            .skip
            .as_deref()
            .unwrap()
            .contains("profile")
    );
    assert_eq!(
        p.task_by_name("cdn").unwrap().skip.as_deref(),
        Some("CDN_URL is not set")
    );
    assert_eq!(
        p.ready_message.as_deref(),
        Some("Open http://localhost:3000")
    );
}

#[test]
fn env_layering_profiles_and_overrides() {
    let (_d, c) = cfg(WEBAPP);
    let dev = resolve(&c, &["dev"]).unwrap();
    let server = dev.task_by_name("server").unwrap();
    assert_eq!(server.env["BUILD_DIR"], ".build");
    assert_eq!(server.env["PORT"], "3000");
    assert_eq!(server.env["LOG"], "/home/me/log");

    let test = resolve(&c, &["test"]).unwrap();
    assert_eq!(test.profile.as_deref(), Some("test"));
    assert_eq!(test.task_by_name("server").unwrap().env["NODE_ENV"], "test");
    assert!(
        test.task_by_name("cdn").is_none(),
        "only the selection's closure is planned"
    );

    let sel = Selection {
        names: vec!["dev".into()],
        profile: Some("test".into()),
        overrides: vec![
            ("PORT".into(), "4000".into()),
            ("CDN_URL".into(), "https://cdn".into()),
        ],
        all: false,
    };
    let p = plan::resolve_with_env(&c, &sel, &HashMap::new()).unwrap();
    let server = p.task_by_name("server").unwrap();
    assert_eq!(server.env["BUILD_DIR"], ".build-test");
    assert_eq!(server.env["PORT"], "4000");
    assert_eq!(p.task_by_name("cdn").unwrap().skip, None);
}

#[test]
fn nested_targets_inherit_and_inject_tasks() {
    let (_d, c) = cfg(WEBAPP);
    let p = resolve(&c, &["e2e"]).unwrap();
    assert_eq!(p.profile.as_deref(), Some("e2e"));
    assert_eq!(
        p.task_by_name("fixtures").unwrap().skip,
        None,
        "e2e enables the injected task"
    );
    assert_eq!(
        p.ready_message.as_deref(),
        Some("Open http://localhost:3000")
    );
    assert_eq!(names(&p, &p.roots), ["server", "cdn"]);
}

#[test]
fn selecting_tasks_and_groups_directly() {
    let (_d, c) = cfg(WEBAPP);
    let p = resolve(&c, &["compile"]).unwrap();
    assert_eq!(names(&p, &p.roots), ["compile:server", "compile:common"]);
    assert_eq!(p.tasks.len(), 3);
    assert!(
        resolve(&c, &["nope"])
            .unwrap_err()
            .to_string()
            .contains("unknown task `nope`")
    );
    assert!(
        resolve(&c, &[])
            .unwrap_err()
            .to_string()
            .contains("no `default` target")
    );
}

#[test]
fn reports_config_errors() {
    let err = |yaml: &str| {
        let (_d, c) = cfg(yaml);
        format!("{:#}", resolve(&c, &["a"]).unwrap_err())
    };
    assert!(
        err("tasks:\n  a: { cmd: x, depends_on: b }\n  b: { cmd: x, depends_on: a }\n")
            .contains("dependency cycle: ")
    );
    assert!(err("tasks:\n  a: { cmd: x, depends_on: zz }\n").contains("unknown task `zz`"));
    assert!(err("tasks:\n  a: { cmd: x, ready_on: '(' }\n").contains("invalid ready_on regex"));
    assert!(
        err("tasks:\n  a: { cmd: x, env: { K: '${NEED:?set NEED first}' } }\n")
            .contains("set NEED first")
    );
    assert!(err("tasks:\n  a: { cmd: x, env_file: missing.env }\n").contains("not found"));
    let (_d, c) =
        cfg("tasks:\n  a: { cmd: x, env_file: [{ path: missing.env, required: false }] }\n");
    assert!(resolve(&c, &["a"]).is_ok());
}

#[test]
fn env_files_load_per_profile() {
    let (dir, c) = cfg(
        "env_file: .env\nprofiles:\n  test:\n    env_file: .env.test\ntasks:\n  a: { cmd: x, env: { URL: \"db://$DB_HOST\" } }\n",
    );
    std::fs::write(dir.path().join(".env"), "DB_HOST=localhost\nSECRET=dev\n").unwrap();
    std::fs::write(dir.path().join(".env.test"), "DB_HOST=test-db\n").unwrap();
    let p = resolve(&c, &["a"]).unwrap();
    assert_eq!(p.tasks[0].env["URL"], "db://localhost");
    let sel = Selection {
        names: vec!["a".into()],
        profile: Some("test".into()),
        ..Default::default()
    };
    let p = plan::resolve_with_env(&c, &sel, &HashMap::new()).unwrap();
    assert_eq!(p.tasks[0].env["URL"], "db://test-db");
    assert_eq!(p.tasks[0].env["SECRET"], "dev");
    assert_eq!(p.tasks[0].cwd, PathBuf::from(&c.base_dir));
}

#[test]
fn ready_when_checks_resolve_and_validate() {
    let resolve = |yaml: &str| {
        let cfg = Config::from_str(yaml, "/tmp/p/procgraph.yaml".into(), "/tmp/p".into()).unwrap();
        plan::resolve(
            &cfg,
            &Selection {
                all: true,
                ..Default::default()
            },
        )
    };
    let p = resolve("tasks:\n  db: { ready_when: { tcp: 3306 } }\n").unwrap();
    assert_eq!(
        p.tasks[0].ready_when.as_ref().unwrap().check,
        procgraph::plan::Probe::Tcp("127.0.0.1:3306".into())
    );
    let err = |yaml: &str| format!("{:#}", resolve(yaml).unwrap_err());
    assert!(err("tasks:\n  a: { kind: oneshot }\n").contains("needs a `cmd`"));
    assert!(
        err("tasks:\n  a: { kind: service, ready_when: { tcp: '1' } }\n")
            .contains("service needs a `cmd`")
    );
    assert!(err("tasks:\n  a: { ready_when: { http: 'https://x' } }\n").contains("http:// URL"));
    assert!(
        err("tasks:\n  a: { ready_when: { tcp: '1', cmd: 'true' } }\n").contains("exactly one")
    );
}

#[test]
fn choices_list_targets_groups_then_tasks() {
    use plan::ChoiceKind::*;
    let (_d, c) = cfg(r#"
tasks:
  clean: { cmd: rm -rf out, description: Wipe output }
  compile:
    matrix: { pkg: [server, common] }
    cmd: |
      tsc -p ${pkg}
      echo done
targets:
  dev: { description: Local development, tasks: [compile] }
  build: [clean, compile]
"#);
    let got: Vec<_> = plan::choices(&c)
        .unwrap()
        .into_iter()
        .map(|c| (c.kind, c.name, c.detail))
        .collect();
    let s = |v: &str| v.to_string();
    assert_eq!(
        got,
        vec![
            (Target, s("dev"), s("Local development")),
            (Target, s("build"), s("clean, compile")),
            (Group, s("compile"), s("compile:server, compile:common")),
            (Task, s("clean"), s("Wipe output")),
            (Task, s("compile:server"), s("tsc -p server")),
            (Task, s("compile:common"), s("tsc -p common")),
        ]
    );
}
