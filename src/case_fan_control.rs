use std::{
    error::Error,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use seelen_core::system_state::{FanCurve, FanCurvePoint};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use {std::os::windows::process::CommandExt, windows::Win32::System::Threading::CREATE_NO_WINDOW};

const MIN_DUTY: u8 = 55;
const MAX_DUTY: u8 = 100;
const PWM_TOLERANCE: f32 = 2.0;
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
const DECREASE_DELAY: Duration = Duration::from_secs(30);
const SPIN_UP_DELAY: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(8);

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Worker {
    child: Child,
    stdin: ChildStdin,
    responses: Receiver<io::Result<String>>,
    errors: Receiver<String>,
}

impl Worker {
    fn start(helper: &Path, channel: &CaseFanChannel<'_>) -> Result<Self> {
        let mut command = Command::new(helper);
        // Keep console control events on the coordinator side. The worker restores on stdin EOF.
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW.0);
        command.args([
            "--control",
            channel.control_id,
            channel.fan_id,
            channel.temperature_id,
        ]);
        if let Some(name) = channel.required_temperature_name {
            command.arg(name);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("worker stdin is piped");
        let stdout = child.stdout.take().expect("worker stdout is piped");
        let stderr = child.stderr.take().expect("worker stderr is piped");
        let (sender, responses) = mpsc::sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let (sender, errors) = mpsc::sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(stderr)
                .lines()
                .map_while(std::result::Result::ok)
            {
                if !line.trim().is_empty() {
                    let _ = sender.try_send(line);
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            responses,
            errors,
        })
    }

    fn request(&mut self, command: &str) -> Result<Sample> {
        writeln!(self.stdin, "{command}")?;
        self.stdin.flush()?;
        let line = match self.responses.recv_timeout(RESPONSE_TIMEOUT) {
            Ok(line) => line?,
            Err(error) => {
                let reason = self
                    .errors
                    .recv_timeout(Duration::from_millis(200))
                    .unwrap_or_else(|_| error.to_string());
                return Err(reason.into());
            }
        };
        Ok(serde_json::from_str(&line)?)
    }

    fn finish(mut self, graceful: bool) -> Result<()> {
        let restored = if graceful {
            self.request("restore").map(|_| ())
        } else {
            Ok(())
        };
        // EOF prompts the worker to restore even when its last command failed.
        drop(self.stdin);
        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return if status.success() {
                    restored
                } else {
                    Err(format!("Fan worker exited with {status}").into())
                };
            }
            if Instant::now() >= deadline {
                // Leave the worker alive so a pending hardware call can return to its cleanup.
                return Err("Fan worker did not exit after EOF. Automatic control restoration is unconfirmed".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    temperature_c: Option<f32>,
    rpm: Option<f32>,
    duty_percent: Option<f32>,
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

pub struct CaseFanChannel<'a> {
    pub control_id: &'a str,
    pub fan_id: &'a str,
    pub temperature_id: &'a str,
    pub required_temperature_name: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub temperature_c: Option<f32>,
    pub rpm: Option<f32>,
    pub measured_duty_percent: Option<f32>,
    pub target_duty_percent: u8,
    pub failsafe: Option<&'static str>,
}

fn run(
    worker: &mut Worker,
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
        let sample = worker.request("sample")?;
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
            measured = worker.request(&format!("set {target}"))?;
            if !measured.verifies_duty(target) && target != MAX_DUTY {
                target = policy.target(MAX_DUTY, Instant::now());
                failsafe = Some("PWM rejected, requested full duty");
                measured = worker.request("set 100")?;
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
    helper: &Path,
    channel: &CaseFanChannel<'_>,
    mut should_stop: impl FnMut() -> Result<bool>,
    on_status: impl FnMut(Status) -> Result<()>,
) -> Result<()> {
    if should_stop()? {
        return Ok(());
    }
    let mut worker = Worker::start(helper, channel)?;
    let result = run(&mut worker, should_stop, on_status);
    let cleanup = worker.finish(result.is_ok());
    match (result, cleanup) {
        (error, Ok(())) | (Ok(()), error) => error,
        (Err(error), Err(cleanup_error)) => {
            Err(format!("{error}. Cleanup: {cleanup_error}").into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut sample: Sample =
            serde_json::from_str(r#"{"temperatureC":60.0,"rpm":null,"dutyPercent":56.0}"#).unwrap();
        assert!(sample.verifies_duty(55));
        assert!(!sample.verifies_duty(75));
        assert!(!sample.rpm_available());
        sample.duty_percent = Some(120.0);
        sample.rpm = Some(900.0);
        assert!(!sample.verifies_duty(100));
        assert!(sample.rpm_available());
    }
}
