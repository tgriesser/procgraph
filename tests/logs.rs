use procgraph::logs::{LogLine, LogStore, Stream};

fn texts(lines: &[LogLine]) -> Vec<&str> {
    lines.iter().map(|l| &*l.text).collect()
}

#[test]
fn per_task_scrollback_drops_oldest_lines() {
    let logs = LogStore::new(1);
    for i in 0..10_001 {
        logs.push(0, Stream::Stdout, &i.to_string());
    }
    let all = logs.tail(Some(0), usize::MAX);
    assert_eq!(all.len(), 10_000);
    assert_eq!(all[0].text.as_ref(), "1");
    assert_eq!(all.last().unwrap().seq, 10_001);
}

#[test]
fn combined_view_has_its_own_capacity() {
    let logs = LogStore::new(3);
    for i in 0..21_000 {
        logs.push(i % 3, Stream::Stdout, &i.to_string());
    }
    let all = logs.tail(None, usize::MAX);
    assert_eq!(all.len(), 20_000);
    assert_eq!(all[0].seq, 1_001);
    for t in 0..3 {
        assert_eq!(
            logs.tail(Some(t), usize::MAX).len(),
            7_000,
            "per-task scrollback keeps lines the combined view dropped"
        );
    }
}

#[test]
fn unknown_tasks_have_no_lines() {
    let logs = LogStore::new(1);
    logs.push(0, Stream::Stdout, "kept");
    let line = logs.push(7, Stream::Stderr, "dropped");
    assert_eq!(line.seq, 2);
    assert!(logs.tail(Some(7), 10).is_empty());
    let (lines, total) = logs.window(Some(7), 10, 0, &|_| true);
    assert!(lines.is_empty());
    assert_eq!(total, 0);
    assert_eq!(texts(&logs.tail(None, 10)), ["kept"]);
}

#[test]
fn clear_one_task_or_everything() {
    let logs = LogStore::new(2);
    logs.push(0, Stream::Stdout, "a1");
    logs.push(1, Stream::Stderr, "b1");
    logs.push(0, Stream::System, "a2");
    logs.push(1, Stream::Stdout, "b2");

    logs.clear(Some(0));
    assert!(logs.tail(Some(0), 10).is_empty());
    assert_eq!(texts(&logs.tail(Some(1), 10)), ["b1", "b2"]);
    assert_eq!(texts(&logs.tail(None, 10)), ["b1", "b2"]);

    logs.push(0, Stream::Stdout, "a3");
    assert_eq!(texts(&logs.tail(None, 10)), ["b1", "b2", "a3"]);

    logs.clear(None);
    for task in [Some(0), Some(1), None] {
        assert!(logs.tail(task, 10).is_empty());
    }
}
