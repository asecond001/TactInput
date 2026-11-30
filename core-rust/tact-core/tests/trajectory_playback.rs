//! Integration test loading every JSON fixture under `../../tests/trajectories/`
//! and asserting 100% deterministic playback through `tact_core::gesture::GestureEngine`.

use std::fs;
use std::path::PathBuf;
use tact_core::gesture::{GestureEngine, GestureEvent, KeyboardLayout, TrajectoryFixture};

fn trajectories_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("trajectories")
}

#[test]
fn all_trajectory_fixtures_pass_100_percent() {
    let dir = trajectories_dir();
    assert!(
        dir.is_dir(),
        "trajectories directory missing at {}",
        dir.display()
    );

    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read trajectories dir")
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    files.sort();
    assert!(
        files.len() >= 7,
        "expected at least 7 trajectory fixtures, found {}",
        files.len()
    );

    for path in &files {
        let raw = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let fixture: TrajectoryFixture = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));

        let mut engine = GestureEngine::new(KeyboardLayout::default_qwerty(), fixture.config);
        let actual = engine.replay_trajectory(&fixture.points);

        assert_eq!(
            actual.len(),
            fixture.expected_events.len(),
            "event count mismatch in fixture '{}' ({}):\nactual:   {actual:?}\nexpected: {:?}",
            fixture.name,
            path.display(),
            fixture.expected_events
        );

        for (idx, (act, exp)) in actual
            .iter()
            .zip(fixture.expected_events.iter())
            .enumerate()
        {
            match (act, exp) {
                (
                    GestureEvent::GlideCommit {
                        best_word: a_word,
                        candidates: a_cands,
                        keys_traversed: a_keys,
                    },
                    GestureEvent::GlideCommit {
                        best_word: e_word,
                        candidates: e_cands,
                        keys_traversed: e_keys,
                    },
                ) => {
                    assert_eq!(
                        a_word, e_word,
                        "fixture '{}' event #{idx}: best_word mismatch (candidates: {a_cands:?})",
                        fixture.name
                    );
                    assert_eq!(
                        a_keys, e_keys,
                        "fixture '{}' event #{idx}: keys_traversed mismatch",
                        fixture.name
                    );
                    for required in e_cands {
                        assert!(
                            a_cands.contains(required),
                            "fixture '{}' event #{idx}: expected candidate '{required}' in {a_cands:?}",
                            fixture.name
                        );
                    }
                }
                _ => {
                    assert_eq!(act, exp, "fixture '{}' event #{idx} mismatch", fixture.name);
                }
            }
        }
    }
}
