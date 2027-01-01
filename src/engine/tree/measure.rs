//! Manual disk comparison: cargo test --release measure_scan_cache -- --ignored --nocapture

use std::time::{Duration, Instant};

use super::{RelPath, Tree};
use crate::engine::files::{self, Durability};
use crate::engine::tests::{World, coverage};
use crate::engine::{Dir, Engine, Scan, Time};

#[derive(Default)]
struct Samples {
    bytes: usize,
    save: Vec<Duration>,
    load: Vec<Duration>,
    reopen: Vec<Duration>,
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

#[test]
#[ignore = "creates 24,000 files and measures elapsed time"]
fn measure_scan_cache() {
    for count in [4_000, 20_000] {
        let world = World::new();
        for n in 0..count {
            let mut data = vec![b'x'; 128 + n * 73 % 10_000];
            data[..8].copy_from_slice(&(n as u64).to_le_bytes());
            world.write(&format!("src/d{:03}/f{n:05}.rs", n / 100), data);
        }
        let engine = &world.engine;
        let workspace = engine.workspace();
        let generation = engine.store.generation().unwrap();
        // Model settled files without waiting for the timestamp window.
        let mut started = Time::now();
        started.seconds += 10;
        let start = Instant::now();
        let tree = Scan {
            root: Dir::open(workspace).unwrap(),
            store: &engine.store,
            rules: &engine.rules,
            known: &Tree::default(),
            started,
        }
        .run()
        .unwrap();
        let first = start.elapsed();
        let root = tree.dirs[&RelPath::default()].node;
        let mut samples = [Samples::default(), Samples::default()];
        for round in 0..7 {
            for compact in [round % 2 == 0, round % 2 != 0] {
                let times = &mut samples[usize::from(compact)];
                let start = Instant::now();
                let bytes = tree.serialize(workspace, &generation, compact).unwrap();
                files::write_atomic(&engine.scan_file, &bytes, Durability::Cached).unwrap();
                times.save.push(start.elapsed());
                times.bytes = bytes.len();
                let start = Instant::now();
                let (loaded, saved) =
                    Tree::load_from(&engine.scan_file, workspace, &engine.store).unwrap();
                times.load.push(start.elapsed());
                assert_eq!(generation, saved);
                assert_eq!(tree.dirs, loaded.dirs);
                drop(loaded);
                let start = Instant::now();
                let other = Engine::open(engine.store.root(), workspace, &coverage()).unwrap();
                let snapshot = other.snapshot(&world.session).unwrap();
                times.reopen.push(start.elapsed());
                assert_eq!(root, snapshot);
            }
        }
        assert!(samples[1].bytes * 4 < samples[0].bytes);
        for (at, times) in samples.into_iter().enumerate() {
            eprintln!(
                "{count} files v{}: {} bytes, first scan {first:?}, save {:?}, load {:?}, reopen {:?}",
                at + 1,
                times.bytes,
                median(times.save),
                median(times.load),
                median(times.reopen),
            );
        }
    }
}
