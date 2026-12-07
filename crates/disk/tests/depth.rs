//! What reading through a chain of layers costs, measured. It writes a gigabyte into the lowest
//! layer of a disk of 64 GiB, puts layers on it, and times reads of that gigabyte from the top.
//! Run it for the numbers in the API's documentation:
//!
//! ```text
//! for depth in 1 8 16 32 63; do DEPTH=$depth cargo test --release -p disk --test depth -- --ignored --nocapture; done
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use disk::layer::hash_file;
use disk::{Disk, Layer, Options};

const CAPACITY: u64 = 64 << 30;
const DATA: u64 = 1 << 30;
const CLUSTER: u64 = disk::layer::CLUSTER as u64;

/// Half noise and half zeros, so that it compresses as a system's files do, a little.
fn block(seed: u64, bytes: &mut [u8]) {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    for (index, chunk) in bytes.chunks_mut(4096).enumerate() {
        if index % 2 == 1 {
            chunk.fill(0);
            continue;
        }
        for byte in chunk {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
    }
}

fn sealed_on(
    directory: &Path,
    name: &str,
    parent: Option<(&Arc<Layer>, &Path)>,
    fill: impl Fn(&Layer),
) -> (Arc<Layer>, PathBuf) {
    let path = directory.join(name);
    Layer::create(&path, CAPACITY, parent.map(|(_, file)| hash_file(file).unwrap())).unwrap();
    let options = Options {
        commit_interval: None,
        ..Options::default()
    };
    let layer = Layer::open(&path, &options, parent.map(|(layer, _)| layer.clone())).unwrap();
    fill(&layer);
    layer.seal().unwrap();
    drop(layer);
    (
        Arc::new(
            Layer::open(
                &path,
                &Options::read_only(),
                parent.map(|(layer, _)| layer.clone()),
            )
            .unwrap(),
        ),
        path,
    )
}

/// What this program has in memory now, in MiB.
fn resident_mib() -> f64 {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .unwrap()
        / 1024.0
}

#[test]
#[ignore = "a measurement, which takes a minute"]
fn reading_through_a_chain_of_layers() {
    let depth: usize = std::env::var("DEPTH")
        .ok()
        .and_then(|depth| depth.parse().ok())
        .unwrap_or(1);
    let directory = std::env::temp_dir().join(format!("depth-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();

    let made = Instant::now();
    let (mut top, mut file) = sealed_on(&directory, "layer-0", None, |layer| {
        let mut bytes = vec![0; CLUSTER as usize];
        for cluster in 0..DATA / CLUSTER {
            block(cluster, &mut bytes);
            layer.write(cluster * CLUSTER, &bytes).unwrap();
        }
    });
    // What each of the layers on it has written: a few clusters, which is what a machine does.
    for level in 1..depth {
        let (next, path) = sealed_on(
            &directory,
            &format!("layer-{level}"),
            Some((&top, &file)),
            |layer| {
                let mut bytes = vec![0; CLUSTER as usize];
                for cluster in 0..16 {
                    block(1000 + level as u64 * 16 + cluster, &mut bytes);
                    layer
                        .write(
                            (DATA + (level as u64 * 16 + cluster) * CLUSTER) % CAPACITY,
                            &bytes,
                        )
                        .unwrap();
                }
            },
        );
        (top, file) = (next, path);
    }
    drop(top);
    let built = made.elapsed();

    // Opened as the host opens a disk: every layer, from the top.
    let before = resident_mib();
    let opening = Instant::now();
    let mut chain: Option<Arc<Layer>> = None;
    for level in 0..depth {
        let path = directory.join(format!("layer-{level}"));
        chain = Some(Arc::new(
            Layer::open(&path, &Options::read_only(), chain).unwrap(),
        ));
    }
    let opened = opening.elapsed();
    let top = chain.unwrap();
    let resident = resident_mib() - before;

    // Sequential: the gigabyte in megabyte reads.
    let mut buffer = vec![0; 1 << 20];
    let reading = Instant::now();
    for offset in (0..DATA).step_by(buffer.len()) {
        top.read(offset, &mut buffer).unwrap();
    }
    let sequential = DATA as f64 / (1 << 20) as f64 / reading.elapsed().as_secs_f64();

    // Random: 4 KiB at places of the gigabyte, as a program that opens many small files reads.
    let mut small = vec![0; 4096];
    let (reads, mut state) = (200_000u64, 0x1234_5678_9ABC_DEF1u64);
    let reading = Instant::now();
    for _ in 0..reads {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        top.read((state % (DATA / 4096)) * 4096, &mut small).unwrap();
    }
    let random = reads as f64 / reading.elapsed().as_secs_f64();

    println!(
        "depth {depth}: open {:.0} ms, map memory {resident:.0} MiB, sequential {sequential:.0} MiB/s, random 4 KiB {random:.0} reads/s ({:.0} MiB/s); built in {:.0} s",
        opened.as_secs_f64() * 1000.0,
        random * 4096.0 / (1 << 20) as f64,
        built.as_secs_f64()
    );
    std::fs::remove_dir_all(&directory).unwrap();
}
