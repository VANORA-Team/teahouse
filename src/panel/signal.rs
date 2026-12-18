//! Shared values, lazy computations and subscriptions for independent panel updates.

use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use tokio::sync::Notify;

use super::{Kind, Widget};

/// A shared value. Writes from a worker wake each panel displaying the value.
/// Several writes before a frame collapse into the latest value.
pub struct Signal<T>(Arc<Mutex<State<T>>>);

struct State<T> {
    value: Arc<T>,
    revision: Arc<Revision>,
}

// A revision belongs to one snapshot. A memo can retain it without retaining the
// signal's value, and a view can subscribe even after a concurrent write.
#[derive(Default)]
struct Revision {
    stale: AtomicBool,
    subscribers: Mutex<Vec<Weak<Subscription>>>,
}

impl<T> Clone for Signal<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Signal<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(Mutex::new(State {
            value: Arc::new(value),
            revision: Arc::default(),
        })))
    }

    /// Take a snapshot, recording the read inside a memo or reactive widget.
    pub fn get(&self) -> Arc<T> {
        let state = self.0.lock().unwrap();
        record(std::slice::from_ref(&state.revision));
        Arc::clone(&state.value)
    }

    /// Publish a new value and schedule every mounted view of this signal.
    pub fn set(&self, value: T) {
        let mut state = self.0.lock().unwrap();
        let old = std::mem::replace(&mut state.value, Arc::new(value));
        let revision = std::mem::take(&mut state.revision);
        revision.stale.store(true, Ordering::Release);
        drop(state);
        // Neither a task waker nor a user-defined destructor should run under a lock.
        let subscribers = std::mem::take(&mut *revision.subscribers.lock().unwrap());
        for sub in subscribers.into_iter().filter_map(|slot| slot.upgrade()) {
            sub.invalidate();
        }
        drop(old);
    }
}

impl<T: Send + Sync + 'static> Signal<T> {
    /// Lazily transform this signal. The memo also tracks other reads in `compute`.
    pub fn map<U>(&self, compute: impl Fn(&T) -> U + Send + Sync + 'static) -> Memo<U> {
        let source = self.clone();
        Memo::new(move || compute(&source.get()))
    }

    /// Refresh a subtree on the UI thread after a write. Only this signal is
    /// observed. Use [`Widget::reactive`] to track reads in the builder as well.
    pub fn bind(&self, view: impl Fn(&T) -> Widget + Send + Sync + 'static) -> Widget {
        let source = self.clone();
        Widget::reactive(move || {
            let value = source.get();
            untracked(|| view(&value))
        })
    }
}

/// A lazy, shared computation. Its cached snapshot is valid until a signal read
/// by the last computation changes, including reads through other memos.
pub struct Memo<T>(Arc<Derived<T>>);

struct Derived<T> {
    compute: Box<dyn Fn() -> T + Send + Sync>,
    cache: Mutex<Option<Snapshot<T>>>,
}

struct Snapshot<T> {
    value: Arc<T>,
    dependencies: Dependencies,
}

impl<T> Clone for Memo<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Memo<T> {
    /// Create a memo. Keep `compute` pure, as concurrent readers may compute
    /// the same snapshot independently.
    pub fn new(compute: impl Fn() -> T + Send + Sync + 'static) -> Self {
        Self(Arc::new(Derived {
            compute: Box::new(compute),
            cache: Mutex::new(None),
        }))
    }

    /// Return the cached snapshot or recompute it on the calling thread.
    pub fn get(&self) -> Arc<T> {
        let cache = self.0.cache.lock().unwrap();
        if let Some(snapshot) = cache.as_ref()
            && snapshot
                .dependencies
                .iter()
                .all(|dep| !dep.stale.load(Ordering::Acquire))
        {
            record(&snapshot.dependencies);
            return Arc::clone(&snapshot.value);
        }
        drop(cache);

        let (value, dependencies) = collect(&self.0.compute);
        record(&dependencies);
        let value = Arc::new(value);
        let old = self.0.cache.lock().unwrap().replace(Snapshot {
            value: Arc::clone(&value),
            dependencies,
        });
        drop(old);
        value
    }
}

impl<T: Send + Sync + 'static> Memo<T> {
    /// Refresh a subtree when this memo's dependencies change. Other reads in
    /// `view` take snapshots without subscribing the subtree to them.
    pub fn bind(&self, view: impl Fn(&T) -> Widget + Send + Sync + 'static) -> Widget {
        let source = self.clone();
        Widget::reactive(move || {
            let value = source.get();
            untracked(|| view(&value))
        })
    }
}

type Dependencies = Vec<Arc<Revision>>;

thread_local! {
    static READS: RefCell<Option<Dependencies>> = const { RefCell::new(None) };
}

fn record(dependencies: &[Arc<Revision>]) {
    READS.with_borrow_mut(|reads| {
        if let Some(reads) = reads {
            for dep in dependencies {
                if !reads.iter().any(|other| Arc::ptr_eq(other, dep)) {
                    reads.push(Arc::clone(dep));
                }
            }
        }
    });
}

// Restore the enclosing computation even when a nested builder unwinds.
fn untracked<T>(build: impl FnOnce() -> T) -> T {
    struct Restore(Option<Dependencies>);
    impl Drop for Restore {
        fn drop(&mut self) {
            READS.set(self.0.take());
        }
    }
    let _restore = Restore(READS.take());
    build()
}

fn collect<T>(build: impl FnOnce() -> T) -> (T, Dependencies) {
    untracked(|| {
        READS.set(Some(Vec::new()));
        (build(), READS.take().unwrap())
    })
}

impl Widget {
    /// Build a subtree at mount and refresh it before drawing after any signal
    /// or memo read by the last build changes. Keep the builder pure.
    pub fn reactive(build: impl Fn() -> Widget + Send + Sync + 'static) -> Self {
        let mut subscription: Option<Arc<Subscription>> = None;
        let refresh = move |panel: &Arc<Invalidation>| {
            if let Some(sub) = &subscription
                && !sub.changed.load(Ordering::Acquire)
            {
                return None;
            }
            // Each build owns a fresh subscription. Old branches and detached
            // widgets leave only weak references behind.
            drop(subscription.take());
            let (body, dependencies) = collect(&build);
            let sub = Arc::new(Subscription {
                panel: Arc::clone(panel),
                changed: AtomicBool::new(false),
            });
            for dep in dependencies {
                let mut slots = dep.subscribers.lock().unwrap();
                // A write between the read and registration needs another frame.
                if dep.stale.load(Ordering::Acquire) {
                    drop(slots);
                    sub.invalidate();
                    break;
                }
                slots.retain(|slot| slot.strong_count() != 0);
                slots.push(Arc::downgrade(&sub));
            }
            subscription = Some(sub);
            Some(body)
        };
        Self::new(Kind::Bound {
            refresh: Box::new(refresh),
            body: Box::new(Self::text("")),
        })
    }
}

pub(super) type Refresh = Box<dyn FnMut(&Arc<Invalidation>) -> Option<Widget> + Send + Sync>;

struct Subscription {
    panel: Arc<Invalidation>,
    changed: AtomicBool,
}

impl Subscription {
    fn invalidate(&self) {
        self.changed.store(true, Ordering::Release);
        self.panel.bindings.store(true, Ordering::Release);
        self.panel.invalidate();
    }
}

#[derive(Default)]
pub(super) struct Invalidation {
    dirty: AtomicBool,
    bindings: AtomicBool,
    /// Bumped when the layout a measurement depends on changes, so a viewport
    /// can keep the rows it measured for an unchanged tree and width.
    measured: AtomicU64,
    wake: Notify,
}

impl Invalidation {
    pub(super) fn invalidate(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            self.wake.notify_one();
        }
    }

    /// Record that measurements taken before are stale without asking for a
    /// frame, for a rebuild that is already being drawn.
    pub(super) fn bump_measure(&self) {
        self.measured.fetch_add(1, Ordering::AcqRel);
    }

    /// Record stale measurements and schedule a frame for the new layout.
    pub(super) fn remeasure(&self) {
        self.bump_measure();
        self.invalidate();
    }

    pub(super) fn measure_epoch(&self) -> u64 {
        self.measured.load(Ordering::Acquire)
    }

    // A component or theme repaint needs no binding reconciliation.
    pub(super) fn begin_frame(&self) -> bool {
        self.dirty.store(false, Ordering::Release);
        self.bindings.swap(false, Ordering::AcqRel)
    }

    pub(super) async fn changed(&self) {
        // A draw for some other reason may already have consumed a notification.
        while !self.dirty.load(Ordering::Acquire) {
            self.wake.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        task::{Context, Waker},
    };

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::panel::Panel;

    fn dirty(panel: &Panel) -> bool {
        pin!(panel.changed())
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_ready()
    }

    fn draw(panel: &mut Panel) -> String {
        let mut terminal = Terminal::new(TestBackend::new(1, 1)).unwrap();
        terminal
            .draw(|frame| panel.draw(frame, frame.area()))
            .unwrap();
        terminal.backend().buffer()[(0, 0)].symbol().to_owned()
    }

    #[test]
    fn cached_nested_memos_follow_only_the_selected_branch() {
        let left = Signal::new(1);
        let right = Signal::new(2);
        let select = Signal::new(true);
        let doubled = left.map(|n| n * 2);
        let other = right.clone();
        let selected = select.map(move |first| if *first { *doubled.get() } else { *other.get() });
        let label = Memo::new(move || selected.get().to_string());
        let cached = label.get();
        let mut panel = Panel::new(label.bind(|s| Widget::text(s.clone())));
        right.set(3);
        assert!(!dirty(&panel));
        assert!(Arc::ptr_eq(&cached, &label.get()));
        std::thread::spawn(move || left.set(4)).join().unwrap();
        assert!(dirty(&panel));
        assert_eq!(draw(&mut panel), "8");
        select.set(false);
        assert_eq!(draw(&mut panel), "3");
        right.set(5);
        assert_eq!(draw(&mut panel), "5");
    }

    #[test]
    fn reactive_views_release_old_reads_and_explicit_bindings_ignore_them() {
        let visible = Signal::new(true);
        let source = Signal::new(1);
        let value = source.map(|n| n.to_string());
        let show = visible.clone();
        let mut panel = Panel::new(Widget::reactive(move || {
            if *show.get() {
                Widget::text((*value.get()).clone())
            } else {
                Widget::text("-")
            }
        }));
        source.set(2);
        assert_eq!(draw(&mut panel), "2");
        visible.set(false);
        assert_eq!(draw(&mut panel), "-");
        source.set(3);
        assert!(!dirty(&panel));
        let read = source.clone();
        let trigger = Signal::new(());
        panel.replace(trigger.bind(move |_| Widget::text(read.get().to_string())));
        visible.set(true);
        source.set(4);
        assert!(!dirty(&panel));
        trigger.set(());
        assert_eq!(draw(&mut panel), "4");
    }
}
