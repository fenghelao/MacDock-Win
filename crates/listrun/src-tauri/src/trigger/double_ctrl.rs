//! M4.4 double-Ctrl trigger: the Ctrl state machine fed by the keyboard hook.
//!
//! Tapping the left Ctrl twice (or the right Ctrl twice) within the interval
//! opens the M4.0 quick switch. `RegisterHotKey` cannot report a lone
//! modifier, so this rides on the one low-level keyboard hook of
//! [`super::typed`] (on by default, own switch).
//!
//! Data minimisation (`SECURITY.md`): the machine keeps **one Ctrl side and
//! two press/release timestamps**, nothing else. Every other key only resets
//! it — its code is looked at to see "not Ctrl" and dropped at once; no key
//! is recorded, buffered or written anywhere. It never swallows a key (Ctrl
//! always reaches the application) and it is pure: no Windows call, so the
//! hook callback stays within its budget (design §3, pitfall #1).
//!
//! Rules:
//! * only the key-down interval of Ctrl itself counts: the second press must
//!   come within the interval of the first, on the same side;
//! * any other key pressed in between resets (Ctrl+C, Ctrl+Shift...), and so
//!   does an injected Ctrl (another program's `SendInput`);
//! * auto-repeat while Ctrl is held is ignored — a held Ctrl is not a tap;
//! * the hit fires when the second press is released as a tap (within
//!   [`TAP_HOLD_MS`]), so a quick tap followed by Ctrl+C or a Ctrl held for
//!   Ctrl+wheel never opens anything; after a hit the machine starts over.
//!
//! Anything unexpected resets the machine: at worst a double tap is missed,
//! never a key lost or a spurious trigger (fail-open).

/// Default interval between the two presses.
pub const DEFAULT_INTERVAL_MS: u32 = 300;
/// Bounds of the interval setting.
pub const MIN_INTERVAL_MS: u32 = 100;
pub const MAX_INTERVAL_MS: u32 = 600;
/// The second press must be released within this to count as a tap.
pub const TAP_HOLD_MS: u32 = 500;

const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Left or right Ctrl as the low-level hook reports it (`VK_LCONTROL` /
/// `VK_RCONTROL`); every other code is "not Ctrl".
pub fn ctrl_side(vk: u32) -> Option<Side> {
    match vk {
        VK_LCONTROL => Some(Side::Left),
        VK_RCONTROL => Some(Side::Right),
        _ => None,
    }
}

/// One keyboard event as the machine sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub vk: u32,
    pub down: bool,
    /// `LLKHF_INJECTED`: produced by `SendInput`, not by a keyboard.
    pub injected: bool,
    /// Event time in milliseconds (`KBDLLHOOKSTRUCT.time`, wraps).
    pub time_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    /// First press of `side` at `at`; `released` once its key went up.
    First { side: Side, at: u32, released: bool },
    /// Second press within the interval; a hit if released as a tap.
    Second { side: Side, at: u32 },
}

/// The double-Ctrl state machine (lives on the hook thread).
#[derive(Debug, Default)]
pub struct DoubleCtrl {
    phase: Phase,
}

impl DoubleCtrl {
    /// Feeds one event; `true` when it completes a double tap.
    pub fn observe(&mut self, stroke: &Stroke, interval_ms: u32) -> bool {
        let interval = interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
        let side = if stroke.injected {
            None
        } else {
            ctrl_side(stroke.vk)
        };
        let now = stroke.time_ms;
        if !stroke.down {
            // Only the release of the tracked Ctrl matters.
            match self.phase {
                Phase::First {
                    side: first,
                    at,
                    released: false,
                } if side == Some(first) => {
                    self.phase = Phase::First {
                        side: first,
                        at,
                        released: true,
                    };
                }
                Phase::Second { side: second, at } if side == Some(second) => {
                    self.phase = Phase::Idle;
                    return now.wrapping_sub(at) <= TAP_HOLD_MS;
                }
                _ => {}
            }
            return false;
        }
        let Some(side) = side else {
            // Another key (or an injected Ctrl) in between: start over.
            self.phase = Phase::Idle;
            return false;
        };
        self.phase = match self.phase {
            // Auto-repeat of a held Ctrl.
            Phase::First {
                side: first,
                released: false,
                ..
            } if first == side => self.phase,
            Phase::Second { side: second, .. } if second == side => self.phase,
            Phase::First {
                side: first,
                at,
                released: true,
            } if first == side && now.wrapping_sub(at) <= interval => {
                Phase::Second { side, at: now }
            }
            // Too late, or the other Ctrl: this press is a new first one.
            _ => Phase::First {
                side,
                at: now,
                released: false,
            },
        };
        false
    }

    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
    }

    pub fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_C: u32 = 0x43;
    const VK_LSHIFT: u32 = 0xA0;
    const VK_LMENU: u32 = 0xA4;
    const VK_CONTROL: u32 = 0x11;

    /// Drives the real machine with a script of `(vk, down, time)` events;
    /// returns the times at which it reported a hit.
    fn run(script: &[(u32, bool, u32)], interval: u32) -> Vec<u32> {
        let mut machine = DoubleCtrl::default();
        script
            .iter()
            .filter(|(vk, down, time)| {
                machine.observe(
                    &Stroke {
                        vk: *vk,
                        down: *down,
                        injected: false,
                        time_ms: *time,
                    },
                    interval,
                )
            })
            .map(|(_, _, time)| *time)
            .collect()
    }

    fn tap(vk: u32, at: u32) -> [(u32, bool, u32); 2] {
        [(vk, true, at), (vk, false, at + 60)]
    }

    fn taps(vk: u32, times: &[u32]) -> Vec<(u32, bool, u32)> {
        times.iter().flat_map(|at| tap(vk, *at)).collect()
    }

    #[test]
    fn two_taps_of_the_same_ctrl_within_the_interval_hit_on_release() {
        assert_eq!(run(&taps(VK_LCONTROL, &[1_000, 1_250]), 300), vec![1_310]);
        assert_eq!(run(&taps(VK_RCONTROL, &[1_000, 1_300]), 300), vec![1_360]);
        // Nothing fires on the second press itself.
        assert!(run(
            &[tap(VK_LCONTROL, 0).to_vec(), vec![(VK_LCONTROL, true, 200)]].concat(),
            300
        )
        .is_empty());
    }

    #[test]
    fn the_interval_is_measured_between_presses_and_is_configurable() {
        assert!(run(&taps(VK_LCONTROL, &[1_000, 1_301]), 300).is_empty());
        assert_eq!(run(&taps(VK_LCONTROL, &[1_000, 1_301]), 400), vec![1_361]);
        assert!(run(&taps(VK_LCONTROL, &[1_000, 1_150]), 100).is_empty());
        // Out-of-range settings are clamped to 100–600 ms.
        assert_eq!(run(&taps(VK_LCONTROL, &[1_000, 1_090]), 10), vec![1_150]);
        assert!(run(&taps(VK_LCONTROL, &[1_000, 1_700]), 5_000).is_empty());
        // A late second press becomes the first of a new pair.
        assert_eq!(
            run(&taps(VK_LCONTROL, &[1_000, 1_400, 1_600]), 300),
            vec![1_660]
        );
    }

    #[test]
    fn left_and_right_ctrl_do_not_pair_with_each_other() {
        let script = [tap(VK_LCONTROL, 0), tap(VK_RCONTROL, 150)].concat();
        assert!(run(&script, 300).is_empty());
        // Right, left, left: the left pair counts.
        let script = [
            tap(VK_RCONTROL, 0),
            tap(VK_LCONTROL, 100),
            tap(VK_LCONTROL, 250),
        ]
        .concat();
        assert_eq!(run(&script, 300), vec![310]);
    }

    #[test]
    fn any_other_key_in_between_resets() {
        for other in [KEY_C, VK_LSHIFT, VK_LMENU, VK_CONTROL] {
            let script = [
                tap(VK_LCONTROL, 0).to_vec(),
                vec![(other, true, 100), (other, false, 120)],
                tap(VK_LCONTROL, 200).to_vec(),
            ]
            .concat();
            assert!(run(&script, 300).is_empty(), "{other:#x}");
        }
        // Ctrl+C while the first Ctrl is still held.
        let script = [
            (VK_LCONTROL, true, 0),
            (KEY_C, true, 40),
            (KEY_C, false, 80),
            (VK_LCONTROL, false, 100),
        ];
        let script = [script.to_vec(), tap(VK_LCONTROL, 200).to_vec()].concat();
        assert!(run(&script, 300).is_empty());
        // A quick tap followed by Ctrl+C: the C before the release cancels.
        let script = [
            tap(VK_LCONTROL, 0).to_vec(),
            vec![(VK_LCONTROL, true, 150), (KEY_C, true, 190)],
            vec![(KEY_C, false, 220), (VK_LCONTROL, false, 240)],
        ]
        .concat();
        assert!(run(&script, 300).is_empty());
        // Releases of other keys (typed before the taps) do not reset.
        let script = [
            tap(VK_LCONTROL, 0).to_vec(),
            vec![(KEY_C, false, 90)],
            tap(VK_LCONTROL, 200).to_vec(),
        ]
        .concat();
        assert_eq!(run(&script, 300), vec![260]);
    }

    #[test]
    fn a_held_ctrl_is_not_a_tap() {
        // Held with auto-repeat (first repeat after 250 ms, then every 33).
        let mut script = vec![(VK_LCONTROL, true, 0)];
        script.extend((0..10).map(|step| (VK_LCONTROL, true, 250 + step * 33)));
        script.push((VK_LCONTROL, false, 600));
        assert!(run(&script, 600).is_empty());
        // A tap, then Ctrl held (e.g. Ctrl+wheel) past the tap limit.
        let script = [
            tap(VK_LCONTROL, 0).to_vec(),
            vec![(VK_LCONTROL, true, 200)],
            (0..8)
                .map(|step| (VK_LCONTROL, true, 450 + step * 33))
                .collect(),
            vec![(VK_LCONTROL, false, 200 + TAP_HOLD_MS + 1)],
        ]
        .concat();
        assert!(run(&script, 300).is_empty());
    }

    #[test]
    fn a_hit_starts_over_and_injected_ctrl_never_counts() {
        // Three taps: one hit; four taps: two.
        assert_eq!(run(&taps(VK_LCONTROL, &[0, 200, 400]), 300), vec![260]);
        assert_eq!(
            run(&taps(VK_LCONTROL, &[0, 200, 400, 600]), 300),
            vec![260, 660]
        );
        let mut machine = DoubleCtrl::default();
        let mut feed = |vk: u32, down: bool, injected: bool, time_ms: u32| {
            machine.observe(
                &Stroke {
                    vk,
                    down,
                    injected,
                    time_ms,
                },
                300,
            )
        };
        feed(VK_LCONTROL, true, false, 0);
        feed(VK_LCONTROL, false, false, 50);
        assert!(!feed(VK_LCONTROL, true, true, 100));
        assert!(!feed(VK_LCONTROL, false, true, 150));
        // The injected press reset the pair: this is a new first press.
        feed(VK_LCONTROL, true, false, 200);
        assert!(!feed(VK_LCONTROL, false, false, 250));
    }

    #[test]
    fn the_millisecond_clock_may_wrap() {
        let start = u32::MAX - 100;
        let script = [
            tap(VK_LCONTROL, start).to_vec(),
            vec![
                (VK_LCONTROL, true, start.wrapping_add(200)),
                (VK_LCONTROL, false, start.wrapping_add(260)),
            ],
        ]
        .concat();
        assert_eq!(run(&script, 300), vec![start.wrapping_add(260)]);
    }

    #[test]
    fn reset_forgets_a_pending_first_tap() {
        let mut machine = DoubleCtrl::default();
        assert!(machine.is_idle());
        let stroke = |down: bool, time_ms: u32| Stroke {
            vk: VK_LCONTROL,
            down,
            injected: false,
            time_ms,
        };
        machine.observe(&stroke(true, 0), 300);
        machine.observe(&stroke(false, 50), 300);
        assert!(!machine.is_idle());
        machine.reset();
        machine.observe(&stroke(true, 100), 300);
        assert!(!machine.observe(&stroke(false, 150), 300));
    }
}
