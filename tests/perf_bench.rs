//! Layout-cost measurements for a long document and a generated list.
//!
//! Cold rounds include document construction. Warm rounds start with measured
//! geometry and report the cost of a new window, resize, or source update.
//! Run the ignored tests in release mode.
//!
//! ```text
//! cargo test --release --locked -p teahouse --test perf_bench -- --ignored --nocapture --test-threads=1
//! ```

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use teahouse::{Document, Selection, VirtualItem, VirtualList};

const WIDTH: u16 = 120;
const WINDOW: usize = 40;
const CACHE_LIMIT: usize = 2 * WINDOW;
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
    let mut inventory = document().with_cache_limit(CACHE_LIMIT);
    let rows = inventory.line_count(WIDTH);
    println!(
        "{} blocks, {rows} rows, {} rows cached",
        inventory.len(),
        inventory.cached_rows()
    );

    measure("build and measure 2000 blocks", || {
        document().with_cache_limit(CACHE_LIMIT).line_count(WIDTH)
    });

    let mut appended = document().with_cache_limit(CACHE_LIMIT);
    appended.line_count(WIDTH);
    measure("append one block and update row count", || {
        appended.push_text("one more line that wraps at the width it is given");
        appended.line_count(WIDTH)
    });

    measure("build a document, paint its first window", || {
        let mut document = document();
        document.rows_from(0, WINDOW, WIDTH).len()
    });

    let mut scrolling = document().with_cache_limit(CACHE_LIMIT);
    let end = scrolling.line_count(WIDTH);
    let mut offset = end - 2 * WINDOW;
    measure("scroll a deep window with a row budget", || {
        let rows = scrolling.rows_from(offset, WINDOW, WIDTH).len();
        offset -= WINDOW;
        rows
    });

    let mut searching = document().with_cache_limit(CACHE_LIMIT);
    searching.line_count(WIDTH);
    measure("search rendered rows with a row budget", || {
        searching.find("second item", WIDTH).len()
    });

    let mut resized = document().with_cache_limit(CACHE_LIMIT);
    resized.line_count(WIDTH);
    let mut next = WIDTH + 10;
    measure("width change relayout", || {
        let rows = resized.line_count(next);
        next = if next == WIDTH { WIDTH + 10 } else { WIDTH };
        rows
    });

    let mut selected = document().with_cache_limit(CACHE_LIMIT);
    let end = selected.line_count(WIDTH);
    let mut selection = Selection::new(end - WINDOW, 0);
    selection.extend(end - 1, 5);
    measure("copy a deep 40-row selection", || {
        selection.text(&mut selected, WIDTH).len()
    });

    let mut replacing = document().with_cache_limit(CACHE_LIMIT);
    replacing.line_count(WIDTH);
    let mut turn = BLOCKS;
    measure("replace one block and update row count", || {
        replacing.replace(BLOCKS - 1, reply(turn));
        turn += 1;
        replacing.line_count(WIDTH)
    });

    let mut fenced = Document::new().with_cache_limit(0);
    let code = "    let value = step(input);\n";
    fenced.push_markdown(format!("```rust\n{}", code.repeat(20_000)));
    fenced.line_count(WIDTH);
    measure("append to a long fence after eviction", || {
        assert!(fenced.append(0, code));
        fenced.line_count(WIDTH)
    });
}

#[test]
#[ignore = "prints timings; run with --ignored --nocapture"]
fn perf_bench_million_item_list() {
    const ENTRIES: usize = 1_000_000;
    const LIST_WIDTH: u16 = 24;
    const LIST_HEIGHT: u16 = 40;

    let fetched = Arc::new(AtomicUsize::new(0));
    let fetches = Arc::clone(&fetched);
    let mut list = VirtualList::new(ENTRIES, move |index, width| {
        fetches.fetch_add(1, Ordering::Relaxed);
        let number = index + 1;
        let detail = if width >= 18 && number % 5 == 0 {
            "\n    Milestone"
        } else {
            ""
        };
        VirtualItem::new(number.to_string(), format!("  Entry {number}{detail}"))
    })
    .with_index(|id| id.parse::<usize>().ok()?.checked_sub(1));
    println!("{ENTRIES} entries, {LIST_WIDTH}×{LIST_HEIGHT} viewport");

    // Each seek lands in a different uncached region of the generated source.
    let mut destination = 900_000;
    let initial = fetched.load(Ordering::Relaxed);
    measure("seek by id and lay out a distant window", || {
        assert!(list.select_id(&destination.to_string()));
        destination += 10_000;
        list.visible_rows(LIST_WIDTH, LIST_HEIGHT).len()
    });
    let after_seeks = fetched.load(Ordering::Relaxed);
    measure("lay out the same cached list window", || {
        list.visible_rows(LIST_WIDTH, LIST_HEIGHT).len()
    });
    println!(
        "items fetched over {ROUNDS} rounds: {} for seeks, {} for cached windows",
        after_seeks - initial,
        fetched.load(Ordering::Relaxed) - after_seeks,
    );
}
