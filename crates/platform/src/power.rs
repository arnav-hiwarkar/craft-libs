//! Whether the machine runs on battery, in a low-power mode, or hot, so a long job (an export) can
//! pick a lighter plan. Each field is `None` where the OS gives no answer; a caller treats `None`
//! as "don't know", never as "no".
//!
//! [`sample`] reads the system once. A [`PowerProbe`] samples on its own thread (every
//! [`DEFAULT_INTERVAL`] with [`PowerProbe::start`]) and sends each change to its subscribers;
//! [`PowerProbe::with_sampler`] takes any sampler (tests, a host's own source).
//!
//! | | battery | low power | thermal |
//! |---|---|---|---|
//! | macOS | IOKit's time-remaining estimate | `NSProcessInfo` (macOS 12+) | `NSProcessInfo` |
//! | Linux | `/sys/class/power_supply` | `/sys/firmware/acpi/platform_profile` | `None` |
//! | elsewhere | `None` | `None` | `None` |

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// How often [`PowerProbe::start`] samples: a change reaches subscribers within this (plus a
/// sample's own time), under the 5 s a job's plan may lag.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(2);

/// The system's thermal pressure, mildest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThermalState {
    /// No thermal pressure.
    Nominal,
    /// Slightly raised; the system may start to cool itself.
    Fair,
    /// High; the system is throttling. Heavy work should back off.
    Serious,
    /// Critical; the system is throttling hard. Do the least possible.
    Critical,
}

/// One reading of the machine's power situation. `None` means the OS gave no answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PowerState {
    /// Drawing from limited power, including a battery or UPS.
    pub on_battery: Option<bool>,
    /// The user or the system asked to save energy (macOS Low Power Mode; Linux's `low-power`
    /// platform profile).
    pub low_power_mode: Option<bool>,
    /// The system's thermal pressure.
    pub thermal: Option<ThermalState>,
}

/// Reads the power situation now. Cheap (no process is started), but not free: a probe calls it
/// every couple of seconds, not every frame.
pub fn sample() -> PowerState {
    native::sample()
}

type Subscribers = Arc<Mutex<Vec<Sender<PowerState>>>>;

/// Samples the power situation on its own thread and tells subscribers of each change. Dropping
/// it stops the thread.
#[derive(Debug)]
pub struct PowerProbe {
    latest: Arc<Mutex<PowerState>>,
    subscribers: Subscribers,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl PowerProbe {
    /// Samples the system every [`DEFAULT_INTERVAL`]. Errors only when the thread can't start.
    pub fn start() -> std::io::Result<Self> {
        Self::with_sampler(DEFAULT_INTERVAL, sample)
    }

    /// Calls `sampler` once on the calling thread, then at a positive `interval` on the probe's thread.
    pub fn with_sampler(interval: Duration, mut sampler: impl FnMut() -> PowerState + Send + 'static) -> std::io::Result<Self> {
        if interval.is_zero() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "power sampling interval must be positive"));
        }
        let first = sampler();
        let latest = Arc::new(Mutex::new(first));
        let subscribers: Subscribers = Arc::default();
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = {
            let latest = Arc::clone(&latest);
            let subscribers = Arc::clone(&subscribers);
            std::thread::Builder::new().name("power-probe".into()).spawn(move || {
                // a message or a hang-up both mean stop
                while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(interval) {
                    let now = sampler();
                    publish(&latest, &subscribers, now);
                }
            })?
        };
        Ok(Self { latest, subscribers, stop: Some(stop), thread: Some(thread) })
    }

    /// The most recent reading.
    pub fn latest(&self) -> PowerState {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A receiver that gets the current reading at once, then each reading that differs from the
    /// one before. Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<PowerState> {
        let (tx, rx) = mpsc::channel();
        let mut subscribers = self.subscribers.lock().unwrap_or_else(PoisonError::into_inner);
        // under the subscriber lock, so a change published meanwhile comes after this one
        let _ = tx.send(self.latest());
        subscribers.push(tx);
        rx
    }
}

/// Stores `now` and sends it to every live subscriber when it differs from the stored reading.
fn publish(latest: &Mutex<PowerState>, subscribers: &Mutex<Vec<Sender<PowerState>>>, now: PowerState) {
    let mut subscribers = subscribers.lock().unwrap_or_else(PoisonError::into_inner);
    {
        let mut latest = latest.lock().unwrap_or_else(PoisonError::into_inner);
        if *latest == now {
            return;
        }
        *latest = now;
    }
    subscribers.retain(|tx| tx.send(now).is_ok());
}

impl Drop for PowerProbe {
    fn drop(&mut self) {
        drop(self.stop.take());
        if self.thread.take().is_some_and(|thread| thread.join().is_err()) {
            log::warn!("the power probe's sampler panicked");
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{PowerState, ThermalState};
    use objc2_foundation::NSProcessInfo;

    pub(super) fn sample() -> PowerState {
        let info = NSProcessInfo::processInfo();
        // `isLowPowerModeEnabled` exists from macOS 12; earlier it would raise
        let low_power_mode = objc2::available!(macos = 12.0).then(|| info.isLowPowerModeEnabled());
        let thermal = match info.thermalState().0 {
            0 => Some(ThermalState::Nominal),
            1 => Some(ThermalState::Fair),
            2 => Some(ThermalState::Serious),
            3 => Some(ThermalState::Critical),
            _ => None,
        };
        PowerState { on_battery: on_battery(craft_appkit::time_remaining_estimate()), low_power_mode, thermal }
    }

    /// IOKit's estimate: `-2.0` (unlimited) on external power; `-1.0` (still estimating) or a
    /// number of seconds on battery.
    pub(super) fn on_battery(estimate: f64) -> Option<bool> {
        if estimate == -2.0 {
            Some(false)
        } else if estimate == -1.0 || estimate >= 0.0 {
            Some(true)
        } else {
            None
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::PowerState;
    use std::path::Path;

    pub(super) fn sample() -> PowerState {
        PowerState {
            on_battery: on_battery(Path::new("/sys/class/power_supply")),
            low_power_mode: low_power_mode(Path::new("/sys/firmware/acpi/platform_profile")),
            thermal: None,
        }
    }

    pub(super) fn low_power_mode(profile: &Path) -> Option<bool> {
        std::fs::read_to_string(profile).ok().map(|value| value.trim() == "low-power")
    }

    /// On battery when a system battery is discharging and no mains or USB supply is online. Returns
    /// unknown when the available readings identify neither source.
    pub(super) fn on_battery(supplies: &Path) -> Option<bool> {
        let read = |dir: &Path, name: &str| std::fs::read_to_string(dir.join(name)).map(|s| s.trim().to_owned()).unwrap_or_default();
        let mut discharging = false;
        let mut external = false;
        for entry in std::fs::read_dir(supplies).ok()?.flatten() {
            let dir = entry.path();
            match read(&dir, "type").as_str() {
                "Battery" if read(&dir, "scope") != "Device" => discharging |= read(&dir, "status") == "Discharging",
                kind if kind == "Mains" || kind.starts_with("USB") => external |= read(&dir, "online") == "1",
                _ => {}
            }
        }
        if external { Some(false) } else { discharging.then_some(true) }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod native {
    use super::PowerState;

    pub(super) fn sample() -> PowerState {
        PowerState::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{PowerProbe, PowerState, ThermalState};
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    /// A probe whose sampler returns the last state the test fed it.
    fn fed_probe() -> std::io::Result<(PowerProbe, mpsc::Sender<PowerState>)> {
        let (feed, states) = mpsc::channel();
        let mut current = PowerState::default();
        let probe = PowerProbe::with_sampler(Duration::from_millis(1), move || {
            while let Ok(next) = states.try_recv() {
                current = next;
            }
            current
        })?;
        Ok((probe, feed))
    }

    #[test]
    fn injected_states_reach_subscribers_once_per_change() -> Result<(), Box<dyn std::error::Error>> {
        let (probe, feed) = fed_probe()?;
        let rx = probe.subscribe();
        assert_eq!(rx.recv_timeout(WAIT)?, PowerState::default());

        let hot = PowerState { on_battery: Some(true), low_power_mode: Some(false), thermal: Some(ThermalState::Serious) };
        feed.send(hot)?;
        assert_eq!(rx.recv_timeout(WAIT)?, hot);
        assert_eq!(probe.latest(), hot);

        let low = PowerState { low_power_mode: Some(true), ..hot };
        feed.send(low)?;
        // the unchanged reading in between is not repeated
        assert_eq!(rx.recv_timeout(WAIT)?, low);
        Ok(())
    }

    #[test]
    fn a_late_subscriber_starts_from_the_latest_reading_and_a_dropped_one_is_let_go() -> Result<(), Box<dyn std::error::Error>> {
        let (probe, feed) = fed_probe()?;
        let gone = probe.subscribe();
        drop(gone);
        let state = PowerState { thermal: Some(ThermalState::Critical), ..PowerState::default() };
        feed.send(state)?;
        let first = probe.subscribe();
        // the first message is either the state or the default it replaced; the state comes next at the latest
        let seen = first.recv_timeout(WAIT)?;
        assert!(seen == state || first.recv_timeout(WAIT)? == state);
        drop(probe);
        assert!(matches!(first.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_platform_profile_distinguishes_unknown_and_balanced() -> std::io::Result<()> {
        use super::native::low_power_mode;

        let dir = craft_testkit::TempDir::new("power-profile")?;
        let profile = dir.file("platform_profile")?;
        assert_eq!(low_power_mode(&profile), None);
        std::fs::write(&profile, "balanced\n")?;
        assert_eq!(low_power_mode(&profile), Some(false));
        std::fs::write(&profile, "low-power\n")?;
        assert_eq!(low_power_mode(&profile), Some(true));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_battery_needs_a_discharging_battery_and_no_external_supply() -> std::io::Result<()> {
        use super::native::on_battery;

        let dir = craft_testkit::TempDir::new("power-supply")?;
        let battery = dir.file("BAT0")?;
        let mains = dir.file("AC")?;
        let peripheral = dir.file("mouse")?;
        assert_eq!(on_battery(dir.path()), None);
        std::fs::create_dir(&peripheral)?;
        std::fs::write(peripheral.join("type"), "Battery\n")?;
        std::fs::write(peripheral.join("scope"), "Device\n")?;
        std::fs::write(peripheral.join("status"), "Discharging\n")?;
        assert_eq!(on_battery(dir.path()), None);
        std::fs::create_dir(&battery)?;
        std::fs::write(battery.join("type"), "Battery\n")?;
        std::fs::write(battery.join("status"), "Discharging\n")?;
        assert_eq!(on_battery(dir.path()), Some(true));
        std::fs::create_dir(&mains)?;
        std::fs::write(mains.join("type"), "Mains\n")?;
        std::fs::write(mains.join("online"), "1\n")?;
        assert_eq!(on_battery(dir.path()), Some(false));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_sampling_tolerates_host_telemetry() {
        let _ = super::sample();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_battery_reads_iokits_estimate() {
        use super::native::on_battery;
        assert_eq!(on_battery(-2.0), Some(false));
        assert_eq!(on_battery(-1.0), Some(true));
        assert_eq!(on_battery(3600.0), Some(true));
        assert_eq!(on_battery(-7.0), None);
    }
}
