//! Explicit subscriptions for parts of a panel that change independently.

use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::Notify;

use super::{Kind, Widget};

/// A shared value. Writes from a worker wake each panel displaying the value.
/// Several writes before a frame collapse into the latest value.
pub struct Signal<T>(Arc<Mutex<State<T>>>);

struct State<T> {
    value: Arc<T>,
    subscribers: Vec<Weak<Subscription>>,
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
            subscribers: Vec::new(),
        })))
    }

    /// Take a snapshot without holding the signal lock while using the value.
    pub fn get(&self) -> Arc<T> {
        Arc::clone(&self.0.lock().unwrap().value)
    }

    /// Publish a new value and schedule every mounted view of this signal.
    pub fn set(&self, value: T) {
        let mut state = self.0.lock().unwrap();
        let old = std::mem::replace(&mut state.value, Arc::new(value));
        let mut wake = Vec::new();
        state.subscribers.retain(|slot| {
            let Some(sub) = slot.upgrade() else {
                return false;
            };
            sub.changed.store(true, Ordering::Release);
            if !sub.panel.dirty.swap(true, Ordering::AcqRel) {
                wake.push(Arc::clone(&sub.panel));
            }
            true
        });
        // Neither a task waker nor a user-defined destructor should run under the lock.
        drop(state);
        for panel in wake {
            panel.wake.notify_one();
        }
        drop(old);
    }
}

impl<T: Send + Sync + 'static> Signal<T> {
    /// Build a subtree at mount and refresh it on the UI thread before the next
    /// draw after a write. Only this signal is observed. Keep the builder pure.
    pub fn bind(&self, view: impl Fn(&T) -> Widget + Send + Sync + 'static) -> Widget {
        let source = self.clone();
        let mut subscription = None;
        let refresh = move |panel: &Arc<Invalidation>| {
            let sub = subscription.get_or_insert_with(|| {
                let sub = Arc::new(Subscription {
                    panel: Arc::clone(panel),
                    changed: AtomicBool::new(true),
                });
                let mut state = source.0.lock().unwrap();
                state.subscribers.retain(|slot| slot.strong_count() != 0);
                state.subscribers.push(Arc::downgrade(&sub));
                sub
            });
            sub.changed
                .swap(false, Ordering::AcqRel)
                .then(|| view(&source.get()))
        };
        Widget::new(Kind::Bound {
            refresh: Box::new(refresh),
            body: Box::new(Widget::text("")),
        })
    }
}

pub(super) type Refresh = Box<dyn FnMut(&Arc<Invalidation>) -> Option<Widget> + Send + Sync>;

struct Subscription {
    panel: Arc<Invalidation>,
    changed: AtomicBool,
}

#[derive(Default)]
pub(super) struct Invalidation {
    dirty: AtomicBool,
    wake: Notify,
}

impl Invalidation {
    pub(super) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub(super) async fn changed(&self) {
        // A draw for some other reason may already have consumed a notification.
        while !self.dirty.load(Ordering::Acquire) {
            self.wake.notified().await;
        }
    }
}
