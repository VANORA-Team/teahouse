//! Layout-cost measurements for a long document.
//!
//! Each round repeats the same unit of work, including the setup that unit
//! needs, so a cached call from an earlier round cannot look cheap. Run these
//! ignored tests in release mode to see what a window costs:
//!
//! ```text
//! cargo test --release --locked -p teahouse --test perf_bench -- --ignored --nocapture --test-threads=1
//! ```

use std::time::{Duration, Instant};

use teahouse::{Document, Selection};

const WIDTH: u16 = 120;
const WINDOW: usize = 40;
const BLOCKS: usize = 2_000;
const ROUNDS: usize = 7;

fn reply(turn: usize) -> String {
    format!(
        "## Step {turn}\n\nA paragraph that wraps a few times at the width the viewport gives it, \
         mentioning `code` and a [link](https://example.com/{turn}) as it goes.\n\n\
         - first item with enough words to wrap once at a narrow width\n\
         - second item\n\
         - third item\n\n\
         ```rust\nfn step_{turn}(value: usize) -> usize {{\n    value + {turn}\n}}\n```\n",
    )
}

fn document() -> Document {
    let mut document = Document::new();
    for turn in 0..BLOCKS {
        document.push_markdown(reply(turn));
    }
    document
}

fn measure(name: &str, mut work: impl FnMut() -> usize) {
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    for _ in 0..ROUNDS {
        let started = Instant::now();
        let done = work();
        let spent = started.elapsed();
        assert!(done > 0, "{name} did no work");
        best = best.min(spent);
        total += spent;
    }
    println!(
        "{name:<40} best {:>9.3} ms   mean {:>9.3} ms",
        best.as_secs_f64() * 1e3,
        total.as_secs_f64() * 1e3 / ROUNDS as f64,
    );
}

#[test]
#[ignore = "prints timings; run with --ignored --nocapture"]
fn perf_bench() {
    let mut inventory = document();
    let rows = inventory.line_count(WIDTH);
    println!(
        "{} blocks, {rows} rows, {} rows cached",
        inventory.len(),
        inventory.cached_rows()
    );

    measure("build and lay out 2000 blocks", || {
        document().line_count(WIDTH)
    });

    let mut appended = document();
    appended.line_count(WIDTH);
    measure("append one block, repaint every row", || {
        appended.push_text("one more line that wraps at the width it is given");
        appended.line_count(WIDTH)
    });

    measure("build a document, paint its first window", || {
        let mut document = document();
        document.rows_from(0, WINDOW, WIDTH).len()
    });

    let mut scrolling = document();
    let mut offset = 0;
    measure("scroll one window down", || {
        let rows = scrolling.rows_from(offset, WINDOW, WIDTH).len();
        offset += WINDOW;
        rows
    });

    let mut resized = document();
    resized.line_count(WIDTH);
    let mut next = WIDTH + 10;
    measure("width change relayout", || {
        let rows = resized.line_count(next);
        next = if next == WIDTH { WIDTH + 10 } else { WIDTH };
        rows
    });

    let mut selected = document();
    selected.line_count(WIDTH);
    let mut selection = Selection::new(0, 0);
    selection.extend(WINDOW, 5);
    measure("copy a 40-row selection", || {
        selection.text(&mut selected, WIDTH).len()
    });

    let mut replacing = document();
    replacing.line_count(WIDTH);
    let mut turn = BLOCKS;
    measure("replace one block, repaint every row", || {
        replacing.replace(BLOCKS - 1, reply(turn));
        turn += 1;
        replacing.line_count(WIDTH)
    });
}
