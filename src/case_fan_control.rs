use std::{
    error::Error,
    thread,
    time::{Duration, Instant},
};

use seelen_core::system_state::{FanCurve, FanCurvePoint};

const MIN_DUTY: u8 = 55;
const MAX_DUTY: u8 = 100;
const PWM_TOLERANCE: f32 = 2.0;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
const DECREASE_DELAY: Duration = Duration::from_secs(30);
const SPIN_UP_DELAY: Duration = Duration::from_secs(10);

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub temperature_c: Option<f32>,
    pub rpm: Option<f32>,
    pub duty_percent: Option<f32>,
}

impl Sample {
    fn measured_duty(&self) -> Option<f32> {
        self.duty_percent
            .filter(|duty| (0.0..=100.0).contains(duty))
    }

    fn verifies_duty(&self, target: u8) -> bool {
        self.measured_duty()
            .is_some_and(|duty| (duty - f32::from(target)).abs() <= PWM_TOLERANCE)
    }

    fn rpm_available(&self) -> bool {
        self.rpm.is_some_and(|rpm| rpm.is_finite() && rpm > 0.0)
    }
}

pub trait FanHardware {
    fn sample(&mut self) -> Result<Sample>;
    fn set_duty(&mut self, duty: u8) -> Result<Sample>;
    fn restore(&mut self) -> Result<()>;
}

struct DutyPolicy {
    applied: u8,
    cooler_since: Option<Instant>,
}

impl DutyPolicy {
    fn target(&mut self, requested: u8, now: Instant) -> u8 {
        if requested >= self.applied
            || now.duration_since(*self.cooler_since.get_or_insert(now)) >= DECREASE_DELAY
        {
            self.cooler_since = None;
            self.applied = requested;
        }
        self.applied
    }
}

pub struct Status {
    pub temperature_c: Option<f32>,
    pub rpm: Option<f32>,
    pub measured_duty_percent: Option<f32>,
    pub target_duty_percent: u8,
    pub failsafe: Option<&'static str>,
}

fn run(
    hardware: &mut impl FanHardware,
    mut should_stop: impl FnMut() -> Result<bool>,
    mut on_status: impl FnMut(Status) -> Result<()>,
) -> Result<()> {
    let curve = FanCurve::new(vec![
        FanCurvePoint {
            temperature_c: 50.0,
            duty_percent: MIN_DUTY,
        },
        FanCurvePoint {
            temperature_c: 65.0,
            duty_percent: 75,
        },
        FanCurvePoint {
            temperature_c: 78.0,
            duty_percent: MAX_DUTY,
        },
    ])
    .map_err(|error| error.to_string())?;
    let mut applied = None;
    let mut spin_up_started = Instant::now();
    let mut policy = DutyPolicy {
        applied: MIN_DUTY,
        cooler_since: None,
    };
    while !should_stop()? {
        let cycle_started = Instant::now();
        let sample = hardware.sample()?;
        let temperature_c = sample
            .temperature_c
            .filter(|temp| temp.is_finite() && *temp > 0.0);
        if applied.is_none() {
            policy.applied = sample
                .measured_duty()
                .map_or(MAX_DUTY, |duty| (duty.ceil() as u8).max(MIN_DUTY));
            spin_up_started = Instant::now();
        }
        let failsafe = if temperature_c.is_none() {
            Some("temperature unavailable")
        } else if applied.is_some_and(|target| !sample.verifies_duty(target)) {
            Some("PWM readback mismatch")
        } else if spin_up_started.elapsed() >= SPIN_UP_DELAY && !sample.rpm_available() {
            Some("RPM unavailable after spin-up")
        } else {
            None
        };
        let requested = if failsafe.is_some() {
            MAX_DUTY
        } else {
            curve.duty_percent(temperature_c)
        };
        let mut target = policy.target(requested, Instant::now());
        let mut failsafe = failsafe;
        let mut measured = sample;
        if should_stop()? {
            break;
        }
        if applied != Some(target) || !measured.verifies_duty(target) {
            measured = hardware.set_duty(target)?;
            if !measured.verifies_duty(target) && target != MAX_DUTY {
                target = policy.target(MAX_DUTY, Instant::now());
                failsafe = Some("PWM rejected, requested full duty");
                measured = hardware.set_duty(MAX_DUTY)?;
            }
            if !measured.verifies_duty(target) {
                return Err(format!(
                    "PWM readback does not confirm {target}% duty: {:?}",
                    measured.duty_percent
                )
                .into());
            }
        }
        applied = Some(target);

        on_status(Status {
            temperature_c: measured.temperature_c,
            rpm: measured.rpm,
            measured_duty_percent: measured.measured_duty(),
            target_duty_percent: target,
            failsafe,
        })?;

        while cycle_started.elapsed() < SAMPLE_INTERVAL && !should_stop()? {
            thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

pub fn control(
    mut hardware: impl FanHardware,
    should_stop: impl FnMut() -> Result<bool>,
    on_status: impl FnMut(Status) -> Result<()>,
) -> Result<()> {
    let result = run(&mut hardware, should_stop, on_status);
    let cleanup = hardware.restore();
    match (result, cleanup) {
        (error, Ok(())) | (Ok(()), error) => error,
        (Err(error), Err(cleanup_error)) => {
            Err(format!("{error}. Cleanup: {cleanup_error}").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    struct MockHardware {
        restored: Rc<Cell<u32>>,
        fail_sample: bool,
        applied: u8,
    }

    impl FanHardware for MockHardware {
        fn sample(&mut self) -> Result<Sample> {
            if self.fail_sample {
                return Err("sensor read failed".into());
            }
            Ok(Sample {
                temperature_c: Some(55.0),
                rpm: Some(1500.0),
                duty_percent: Some(f32::from(self.applied)),
            })
        }

        fn set_duty(&mut self, duty: u8) -> Result<Sample> {
            self.applied = duty;
            self.sample()
        }

        fn restore(&mut self) -> Result<()> {
            self.restored.set(self.restored.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn decreases_only_after_thirty_continuous_seconds_below_target() {
        let start = Instant::now();
        let mut policy = DutyPolicy {
            applied: 75,
            cooler_since: None,
        };
        assert_eq!(policy.target(55, start), 75);
        assert_eq!(policy.target(55, start + Duration::from_secs(29)), 75);
        assert_eq!(policy.target(75, start + Duration::from_secs(30)), 75);
        assert_eq!(policy.target(55, start + Duration::from_secs(31)), 75);
        assert_eq!(policy.target(55, start + Duration::from_secs(60)), 75);
        assert_eq!(policy.target(55, start + Duration::from_secs(61)), 55);
        assert_eq!(policy.target(100, start + Duration::from_secs(62)), 100);
    }

    #[test]
    fn detects_absent_rpm_and_invalid_pwm() {
        let mut sample = Sample {
            temperature_c: Some(60.0),
            rpm: None,
            duty_percent: Some(56.0),
        };
        assert!(sample.verifies_duty(55));
        assert!(!sample.verifies_duty(75));
        assert!(!sample.rpm_available());
        sample.duty_percent = Some(120.0);
        sample.rpm = Some(900.0);
        assert!(!sample.verifies_duty(100));
        assert!(sample.rpm_available());
    }

    #[test]
    fn restores_firmware_control_on_stop_and_error() {
        let restored = Rc::new(Cell::new(0));
        let hw = MockHardware {
            restored: Rc::clone(&restored),
            fail_sample: false,
            applied: 60,
        };
        let mut checks = 0;
        let result = control(
            hw,
            || {
                checks += 1;
                Ok(checks >= 2)
            },
            |_| Ok(()),
        );
        assert!(result.is_ok());
        assert_eq!(restored.get(), 1);

        let hw_err = MockHardware {
            restored: Rc::clone(&restored),
            fail_sample: true,
            applied: 60,
        };
        let err = control(hw_err, || Ok(false), |_| Ok(()));
        assert!(err.is_err());
        assert_eq!(restored.get(), 2);
    }
}
