use super::*;
use apache_avro::Reader;
use std::sync::LazyLock;

static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse_str(
        r#"{"type":"record","name":"Row","fields":[{"name":"timestampNs","type":"long"}]}"#,
    )
    .unwrap()
});

const SECOND: i64 = 1_000_000_000;
/// A UTC-aligned 15-minute window start.
const W0: i64 = 1_790_000_100 / 900 * 900 * SECOND;
const W1: i64 = W0 + 900 * SECOND;

fn writer(root: &Path, capture_start_ns: i64) -> WindowAvroWriter {
    let spec = WindowFileSpec {
        label: "Test Avro writer",
        dir: root.join("events"),
        key: "BTCUSDT".into(),
        metadata: vec![("exchange", "test".into())],
    };
    let segment = Some(Duration::from_secs(900));
    let grace = Duration::from_secs(10);
    WindowAvroWriter::new(&SCHEMA, Codec::Null, spec, capture_start_ns, segment, grace)
}

fn row(timestamp_ns: i64) -> Value {
    Value::Record(vec![("timestampNs".into(), Value::Long(timestamp_ns))])
}

fn append(writer: &mut WindowAvroWriter, timestamp_ns: i64) {
    writer.append(timestamp_ns, row(timestamp_ns)).unwrap();
}

/// Finalized files as (name, row timestamps), in name order.
fn files(root: &Path) -> Vec<(String, Vec<i64>)> {
    let mut found = Vec::new();
    let mut dirs = vec![root.join("events")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            // Open files are `{start}.avro`; finalized ones `{start}_{stop}.avro`.
            if !path.file_name().unwrap().to_string_lossy().contains('_') {
                continue;
            }
            let rows = Reader::new(File::open(&path).unwrap())
                .unwrap()
                .map(|value| match value.unwrap() {
                    Value::Record(fields) => match fields[0].1 {
                        Value::Long(timestamp_ns) => timestamp_ns,
                        _ => panic!("unexpected field"),
                    },
                    _ => panic!("unexpected row"),
                })
                .collect();
            found.push((
                path.file_name().unwrap().to_string_lossy().into_owned(),
                rows,
            ));
        }
    }
    found.sort();
    found
}

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("window_writer_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    root
}

#[test]
fn late_events_within_the_grace_period_join_their_window() {
    let root = temp_root("grace");
    let mut writer = writer(&root, W0);
    append(&mut writer, W1 - SECOND / 10);
    // The wall clock passes the boundary before the next event arrives.
    writer.close_expired(W1 + SECOND / 2).unwrap();
    append(&mut writer, W1 + SECOND / 5);
    // Stamped before the boundary but received after it.
    append(&mut writer, W1 - SECOND / 20);
    writer.close_expired(W1 + 10 * SECOND).unwrap();
    writer.close().unwrap();

    assert_eq!(
        files(&root),
        vec![
            (
                format!("{W0}_{}.avro", W1 - SECOND / 20),
                vec![W1 - SECOND / 10, W1 - SECOND / 20]
            ),
            (
                format!("{W1}_{}.avro", W1 + SECOND / 5),
                vec![W1 + SECOND / 5]
            ),
        ]
    );
    assert_eq!(writer.late_rows, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn events_after_the_grace_period_never_start_a_second_file() {
    let root = temp_root("late");
    let mut writer = writer(&root, W0);
    append(&mut writer, W1 - SECOND);
    append(&mut writer, W1 + SECOND);
    writer.close_expired(W1 + 10 * SECOND).unwrap();
    // Window 0 is finalized: the row goes to the open window 1 file.
    append(&mut writer, W1 - 2 * SECOND);
    writer.close_expired(W1 + 920 * SECOND).unwrap();
    // Nothing is open: the row goes to the window after the last finalized one.
    append(&mut writer, W1 - 3 * SECOND);
    writer.close().unwrap();

    let names: Vec<String> = files(&root).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names.len(), 3);
    assert!(names[0].starts_with(&format!("{W0}_")));
    assert!(names[1].starts_with(&format!("{W1}_")));
    assert!(names[2].starts_with(&format!("{}_", W1 + 900 * SECOND)));
    assert_eq!(files(&root)[1].1, vec![W1 + SECOND, W1 - 2 * SECOND]);
    assert_eq!(writer.late_rows, 2);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn idle_windows_close_after_the_grace_period() {
    let root = temp_root("idle");
    // Capture starts partway through window 0, so its file starts there.
    let capture_start = W0 + 100 * SECOND;
    let mut writer = writer(&root, capture_start);
    append(&mut writer, capture_start + SECOND);
    writer.close_expired(W1 + 9 * SECOND).unwrap();
    assert!(
        files(&root).is_empty(),
        "closed before the grace period ended"
    );
    writer.close_expired(W1 + 10 * SECOND).unwrap();
    assert_eq!(
        files(&root),
        vec![(
            format!("{capture_start}_{}.avro", capture_start + SECOND),
            vec![capture_start + SECOND]
        )]
    );
    let _ = fs::remove_dir_all(&root);
}
