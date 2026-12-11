//! The scheduling class of the calling thread, for background jobs (export, previews, proxies)
//! that must not slow down editing, and for work the user is waiting on.
//!
//! A [`ThreadClassGuard`] (or [`with_class`]) saves the thread's native priority exactly, applies
//! a [`ThreadClass`], and puts the saved priority back when it drops, also while a panic unwinds.
//! It is not `Send`: the class belongs to the thread that set it. [`set_current_thread`] changes
//! the class for the rest of the thread's life (a job thread's start hook).
//!
//! - macOS: the thread's QoS class and relative priority (`pthread_set_qos_class_self_np`).
//! - Linux: the thread's nice value. Raising nice can't be undone without `CAP_SYS_NICE` or a
//!   high enough `RLIMIT_NICE`, so a change that could not be put back is refused with
//!   [`QosError::Unrecoverable`] and the thread keeps its priority.
//! - Elsewhere: [`QosError::Unsupported`]; nothing changes.

use std::fmt;
use std::marker::PhantomData;

/// The scheduling class a thread asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThreadClass {
    /// Work the user started and is waiting on: above the default class (macOS
    /// `QOS_CLASS_USER_INITIATED`; Linux nice 0).
    UserInitiated,
    /// FilmCraft's export priority (ADR 0002): macOS `QOS_CLASS_DEFAULT` at relative
    /// priority -15, or Linux nice 5.
    DefaultLowered,
    /// Work nobody is waiting on (macOS `QOS_CLASS_BACKGROUND`; Linux nice 10).
    Background,
}

/// Why a thread's class was not changed (or, from [`ThreadClassGuard`]'s drop, not restored).
#[derive(Debug)]
#[non_exhaustive]
pub enum QosError {
    /// This platform has no per-thread class this module can set.
    Unsupported,
    /// The thread's current priority could not be put back after the change, so the change was
    /// not made (Linux without `CAP_SYS_NICE` or room under `RLIMIT_NICE`; a macOS thread with
    /// no QoS class to return to).
    Unrecoverable,
    /// The system refused to read or change the thread's priority.
    Refused(std::io::Error),
}

impl fmt::Display for QosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("thread scheduling classes are not supported on this platform"),
            Self::Unrecoverable => f.write_str("the thread's priority could not be restored afterwards, so it was left unchanged"),
            Self::Refused(e) => write!(f, "the system refused the thread priority change: {e}"),
        }
    }
}

impl std::error::Error for QosError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(e) => Some(e),
            _ => None,
        }
    }
}

/// A thread's native priority as it was before a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Saved {
    /// macOS QoS class (raw value) and relative priority.
    #[cfg(target_os = "macos")]
    Qos { class: u32, relative: i32 },
    /// Linux nice value.
    #[cfg(target_os = "linux")]
    Nice(i32),
    #[cfg(test)]
    Test(i32),
}

/// The OS side of a class change, swapped for a fake in tests.
trait Backend {
    /// The calling thread's priority now, checked to be one [`Backend::restore`] can return to
    /// after `class` is applied.
    fn save(&self, class: ThreadClass) -> Result<Saved, QosError>;
    fn apply(&self, class: ThreadClass, saved: Saved) -> Result<(), QosError>;
    fn restore(&self, saved: Saved) -> Result<(), QosError>;
}

/// Restores the calling thread's saved priority when dropped, also during a panic's unwind.
/// A restore the system refuses is logged.
#[must_use = "the thread's priority is restored when the guard drops"]
pub struct ThreadClassGuard {
    backend: &'static dyn Backend,
    saved: Saved,
    /// The saved priority belongs to this thread: not `Send`.
    _thread: PhantomData<*const ()>,
}

impl fmt::Debug for ThreadClassGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadClassGuard").field("saved", &self.saved).finish_non_exhaustive()
    }
}

impl ThreadClassGuard {
    /// Saves the calling thread's priority and applies `class` until the guard drops. On error the
    /// thread is as it was. On macOS this requires an assigned class to restore.
    pub fn enter(class: ThreadClass) -> Result<Self, QosError> {
        Self::enter_on(&Native, class)
    }

    fn enter_on(backend: &'static dyn Backend, class: ThreadClass) -> Result<Self, QosError> {
        let saved = backend.save(class)?;
        backend.apply(class, saved)?;
        Ok(Self { backend, saved, _thread: PhantomData })
    }
}

impl Drop for ThreadClassGuard {
    fn drop(&mut self) {
        if let Err(e) = self.backend.restore(self.saved) {
            log::warn!("could not restore a thread's priority: {e}");
        }
    }
}

/// Runs `f` on the calling thread in `class`, then restores the thread's priority, also if `f`
/// panics. When the class can't be applied, `f` does not run.
pub fn with_class<R>(class: ThreadClass, f: impl FnOnce() -> R) -> Result<R, QosError> {
    let _guard = ThreadClassGuard::enter(class)?;
    Ok(f())
}

/// Puts the calling thread in `class` for the rest of its life (a job thread's start hook).
/// On Linux new threads can inherit the calling thread's nice value.
pub fn set_current_thread(class: ThreadClass) -> Result<(), QosError> {
    native::set_class(class)
}

/// The running system.
struct Native;

#[cfg(target_os = "macos")]
mod native {
    use super::{Backend, Native, QosError, Saved, ThreadClass};
    use craft_appkit::{current_qos, set_qos_self};

    const QOS_CLASS_UNSPECIFIED: u32 = 0x00;
    const QOS_CLASS_USER_INITIATED: u32 = 0x19;
    const QOS_CLASS_DEFAULT: u32 = 0x15;
    const QOS_CLASS_BACKGROUND: u32 = 0x09;
    /// `QOS_MIN_RELATIVE_PRIORITY`.
    const LOWEST_RELATIVE: i32 = -15;

    fn target(class: ThreadClass) -> (u32, i32) {
        match class {
            ThreadClass::UserInitiated => (QOS_CLASS_USER_INITIATED, 0),
            ThreadClass::DefaultLowered => (QOS_CLASS_DEFAULT, LOWEST_RELATIVE),
            ThreadClass::Background => (QOS_CLASS_BACKGROUND, 0),
        }
    }

    pub(super) fn set_class(class: ThreadClass) -> Result<(), QosError> {
        let (class, relative) = target(class);
        set_qos_self(class, relative).map_err(QosError::Refused)
    }

    impl Backend for Native {
        fn save(&self, _class: ThreadClass) -> Result<Saved, QosError> {
            let (class, relative) = current_qos().map_err(QosError::Refused)?;
            // a thread with no class can't be given "no class" back
            if class == QOS_CLASS_UNSPECIFIED {
                return Err(QosError::Unrecoverable);
            }
            Ok(Saved::Qos { class, relative })
        }

        fn apply(&self, class: ThreadClass, _saved: Saved) -> Result<(), QosError> {
            set_class(class)
        }

        fn restore(&self, saved: Saved) -> Result<(), QosError> {
            match saved {
                Saved::Qos { class, relative } => set_qos_self(class, relative).map_err(QosError::Refused),
                #[cfg(test)]
                Saved::Test(_) => Err(QosError::Unsupported),
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::{Backend, Native, QosError, Saved, ThreadClass};
    use rustix::process::{Resource, getpriority_process, getrlimit, setpriority_process};
    use rustix::thread::{CapabilitySet, capabilities};

    fn target(class: ThreadClass) -> i32 {
        match class {
            ThreadClass::UserInitiated => 0,
            ThreadClass::DefaultLowered => 5,
            ThreadClass::Background => 10,
        }
    }

    pub(super) fn set_class(class: ThreadClass) -> Result<(), QosError> {
        set_nice(target(class))
    }

    // PRIO_PROCESS with a zero ID addresses the calling thread on Linux.
    fn set_nice(nice: i32) -> Result<(), QosError> {
        setpriority_process(None, nice).map_err(|error| QosError::Refused(error.into()))
    }

    fn may_return_to(nice: i32) -> bool {
        let limit = getrlimit(Resource::Nice).current;
        limit.is_none_or(|limit| (20 - i64::from(nice)) as u64 <= limit)
            || capabilities(None).is_ok_and(|caps| caps.effective.contains(CapabilitySet::SYS_NICE))
    }

    impl Backend for Native {
        fn save(&self, class: ThreadClass) -> Result<Saved, QosError> {
            let nice = getpriority_process(None).map_err(|error| QosError::Refused(error.into()))?;
            if target(class) > nice && !may_return_to(nice) {
                return Err(QosError::Unrecoverable);
            }
            Ok(Saved::Nice(nice))
        }

        fn apply(&self, class: ThreadClass, saved: Saved) -> Result<(), QosError> {
            match saved {
                Saved::Nice(nice) if target(class) == nice => Ok(()),
                Saved::Nice(_) => set_class(class),
                #[cfg(test)]
                Saved::Test(_) => Err(QosError::Unsupported),
            }
        }

        fn restore(&self, saved: Saved) -> Result<(), QosError> {
            match saved {
                Saved::Nice(nice) => set_nice(nice),
                #[cfg(test)]
                Saved::Test(_) => Err(QosError::Unsupported),
            }
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod native {
    use super::{QosError, ThreadClass};

    pub(super) fn set_class(_: ThreadClass) -> Result<(), QosError> {
        Err(QosError::Unsupported)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl Backend for Native {
    fn save(&self, _class: ThreadClass) -> Result<Saved, QosError> {
        Err(QosError::Unsupported)
    }

    fn apply(&self, _class: ThreadClass, _saved: Saved) -> Result<(), QosError> {
        Err(QosError::Unsupported)
    }

    fn restore(&self, _saved: Saved) -> Result<(), QosError> {
        Err(QosError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::{Backend, QosError, Saved, ThreadClass, ThreadClassGuard};
    use std::cell::{Cell, RefCell};

    thread_local! {
        static NICE: Cell<i32> = const { Cell::new(0) };
        static LOG: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
        static REFUSE: Cell<bool> = const { Cell::new(false) };
    }

    /// A thread priority held in a thread-local, so each test thread has its own.
    struct Fake;

    impl Backend for Fake {
        fn save(&self, _class: ThreadClass) -> Result<Saved, QosError> {
            if REFUSE.get() {
                return Err(QosError::Unrecoverable);
            }
            Ok(Saved::Test(NICE.get()))
        }
        fn apply(&self, class: ThreadClass, _saved: Saved) -> Result<(), QosError> {
            let nice = match class {
                ThreadClass::UserInitiated => -1,
                ThreadClass::DefaultLowered => 5,
                ThreadClass::Background => 10,
            };
            NICE.set(nice);
            LOG.with_borrow_mut(|l| l.push(nice));
            Ok(())
        }
        fn restore(&self, saved: Saved) -> Result<(), QosError> {
            match saved {
                Saved::Test(nice) => {
                    NICE.set(nice);
                    Ok(())
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                _ => Err(QosError::Unsupported),
            }
        }
    }

    #[test]
    fn a_scope_applies_the_class_then_restores_the_exact_priority() -> Result<(), QosError> {
        NICE.set(3);
        {
            let _guard = ThreadClassGuard::enter_on(&Fake, ThreadClass::Background)?;
            assert_ne!(NICE.get(), 3);
            {
                let _inner = ThreadClassGuard::enter_on(&Fake, ThreadClass::UserInitiated)?;
                assert_ne!(NICE.get(), 3);
            }
            // nested scopes unwind to the outer class, not to the start
            assert_eq!(LOG.with_borrow(|l| l.first().copied()), Some(NICE.get()));
        }
        assert_eq!(NICE.get(), 3);
        Ok(())
    }

    #[test]
    fn a_scope_restores_the_priority_when_its_work_panics() {
        NICE.set(2);
        let unwound = std::panic::catch_unwind(|| -> Result<(), QosError> {
            let _guard = ThreadClassGuard::enter_on(&Fake, ThreadClass::Background)?;
            assert_ne!(NICE.get(), 2);
            std::panic::resume_unwind(Box::new("job failed"));
        });
        assert!(unwound.is_err());
        assert_eq!(NICE.get(), 2);
    }

    #[test]
    fn a_refused_save_changes_nothing() {
        NICE.set(0);
        REFUSE.set(true);
        assert!(matches!(ThreadClassGuard::enter_on(&Fake, ThreadClass::Background), Err(QosError::Unrecoverable)));
        assert_eq!(NICE.get(), 0);
        assert!(LOG.with_borrow(Vec::is_empty));
    }

    /// The real system: a scope on a fresh thread leaves it at the priority it started with,
    /// whether the class was applied or refused.
    #[test]
    fn the_native_scope_leaves_the_thread_as_it_found_it() {
        let probe = std::thread::spawn(|| {
            let before = super::Native.save(ThreadClass::UserInitiated).ok();
            if let Ok(during) = super::with_class(ThreadClass::Background, || super::Native.save(ThreadClass::UserInitiated).ok())
                && cfg!(target_os = "macos")
            {
                assert_ne!(during, before);
            }
            assert_eq!(super::Native.save(ThreadClass::UserInitiated).ok(), before);
        })
        .join();
        if let Err(payload) = probe {
            std::panic::resume_unwind(payload);
        }
    }
}
