use std::{
    ffi::c_void,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    thread,
    time::{Duration, Instant},
};

use sysinfo::{ProcessRefreshKind, RefreshKind, System};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, HANDLE, WAIT_ABANDONED,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl,
            Threading::{
                CreateMutexW, MUTEX_MODIFY_STATE, OpenMutexW, ReleaseMutex,
                SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::case_fan_control::{FanHardware, Result, Sample};

const PAWNIO_DEVICE: PCWSTR = w!(r"\\?\GLOBALROOT\Device\PawnIO");
const IOCTL_PIO_LOAD_BINARY: u32 = 0xA1B2_2084;
const IOCTL_PIO_EXECUTE_FN: u32 = 0xA1B2_2104;
const FN_NAME_LEN: usize = 32;

const INTEL_MSR_BLOB: &[u8] = include_bytes!("../../../../pawnio/IntelMSR.bin");
const LPC_IO_BLOB: &[u8] = include_bytes!("../../../../pawnio/LpcIO.bin");

const IA32_TEMPERATURE_TARGET: u64 = 0x1A2;
const IA32_PACKAGE_THERM_STATUS: u64 = 0x1B1;

const NCT6687D_CHIP_ID: u16 = 0xD592;
const NCT6687D_LDN_EC: u8 = 0x0B;

// Channel 1 ("Pump Fan" / case fan hub on MSI MPG Z690 EDGE TI WIFI)
const FAN1_RPM_HI: u16 = 0x0142;
const FAN1_RPM_LO: u16 = 0x0143;
const FAN1_PWM_OUT: u16 = 0x0161;
const FAN_CTRL_MODE: u16 = 0x0A00;
const FAN1_MODE_BIT: u8 = 1 << 1;
const FAN_PWM_REQ: u16 = 0x0A01;
const REQ_START: u8 = 0x80;
const REQ_DONE: u8 = 0x40;
const FAN1_PWM_CMD: u16 = 0x0A29;

const EC_PAGE_OFFSET: u16 = 4;
const EC_INDEX_OFFSET: u16 = 5;
const EC_DATA_OFFSET: u16 = 6;
const EC_IDLE_PAGE: u8 = 0xFF;
const EC_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

const WRITE_ATTEMPTS: usize = 3;
const READBACK_ATTEMPTS: usize = 2;
const READBACK_DELAY: Duration = Duration::from_millis(150);
const CMD_SETTLE_DELAY: Duration = Duration::from_millis(50);
const PWM_TOLERANCE: f32 = 2.0;

pub fn is_available() -> bool {
    open_device().is_ok()
}

fn open_device() -> Result<OwnedHandle> {
    let handle = unsafe {
        CreateFileW(
            PAWNIO_DEVICE,
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?
    };
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

fn build_execute_input(fn_name: &str, args: &[u64]) -> Vec<u8> {
    let mut input = vec![0u8; FN_NAME_LEN + args.len() * 8];
    let name_bytes = fn_name.as_bytes();
    let copy_len = name_bytes.len().min(FN_NAME_LEN - 1);
    input[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
    for (i, arg) in args.iter().enumerate() {
        let start = FN_NAME_LEN + i * 8;
        input[start..start + 8].copy_from_slice(&arg.to_le_bytes());
    }
    input
}

struct PawnIoModule {
    handle: OwnedHandle,
}

impl PawnIoModule {
    fn load(blob: &[u8]) -> Result<Self> {
        let handle = open_device()?;
        let mut bytes_returned = 0u32;
        unsafe {
            DeviceIoControl(
                HANDLE(handle.as_raw_handle()),
                IOCTL_PIO_LOAD_BINARY,
                Some(blob.as_ptr().cast::<c_void>()),
                u32::try_from(blob.len())?,
                None,
                0,
                Some(&mut bytes_returned),
                None,
            )?;
        }
        Ok(Self { handle })
    }

    fn execute(&self, fn_name: &str, args: &[u64], out: &mut [u64]) -> Result<usize> {
        let input = build_execute_input(fn_name, args);
        let mut bytes_returned = 0u32;
        let out_ptr = if out.is_empty() {
            None
        } else {
            Some(out.as_mut_ptr().cast::<c_void>())
        };
        let out_len = u32::try_from(std::mem::size_of_val(out))?;
        unsafe {
            DeviceIoControl(
                HANDLE(self.handle.as_raw_handle()),
                IOCTL_PIO_EXECUTE_FN,
                Some(input.as_ptr().cast::<c_void>()),
                u32::try_from(input.len())?,
                out_ptr,
                out_len,
                Some(&mut bytes_returned),
                None,
            )?;
        }
        Ok((bytes_returned as usize) / 8)
    }

    fn pio_outb(&self, port: u16, value: u8) -> Result<()> {
        self.execute(
            "ioctl_pio_outb",
            &[u64::from(port), u64::from(value)],
            &mut [],
        )?;
        Ok(())
    }

    fn pio_inb(&self, port: u16) -> Result<u8> {
        let mut out = [0u64; 1];
        let count = self.execute("ioctl_pio_inb", &[u64::from(port)], &mut out)?;
        if count == 0 {
            return Err(format!("PawnIO ioctl_pio_inb(0x{port:X}) returned no data").into());
        }
        Ok(out[0] as u8)
    }

    fn superio_inb(&self, reg: u8) -> Result<u8> {
        let mut out = [0u64; 1];
        let count = self.execute("ioctl_superio_inb", &[u64::from(reg)], &mut out)?;
        if count == 0 {
            return Err(format!("PawnIO ioctl_superio_inb(0x{reg:X}) returned no data").into());
        }
        Ok(out[0] as u8)
    }

    fn superio_inw(&self, reg: u8) -> Result<u16> {
        let mut out = [0u64; 1];
        let count = self.execute("ioctl_superio_inw", &[u64::from(reg)], &mut out)?;
        if count == 0 {
            return Err(format!("PawnIO ioctl_superio_inw(0x{reg:X}) returned no data").into());
        }
        Ok(out[0] as u16)
    }

    fn superio_outb(&self, reg: u8, value: u8) -> Result<()> {
        self.execute(
            "ioctl_superio_outb",
            &[u64::from(reg), u64::from(value)],
            &mut [],
        )?;
        Ok(())
    }
}

struct OwnedMutex {
    handle: HANDLE,
    locked: bool,
}

impl OwnedMutex {
    fn acquire(
        global_name: PCWSTR,
        local_fallback: Option<PCWSTR>,
        timeout_ms: u32,
        busy_error: &str,
    ) -> Result<Self> {
        let handle = match unsafe { CreateMutexW(None, false, global_name) } {
            Ok(h) => h,
            Err(err) if err.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                match unsafe {
                    OpenMutexW(
                        MUTEX_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                        false,
                        global_name,
                    )
                } {
                    Ok(h) => h,
                    Err(_) => {
                        let fallback = local_fallback.ok_or(err)?;
                        unsafe { CreateMutexW(None, false, fallback)? }
                    }
                }
            }
            Err(err) => return Err(err.into()),
        };

        let wait = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Ok(Self {
                handle,
                locked: true,
            })
        } else {
            let _ = unsafe { CloseHandle(handle) };
            if wait == WAIT_TIMEOUT {
                Err(busy_error.into())
            } else {
                Err(format!("WaitForSingleObject failed: 0x{:X}", wait.0).into())
            }
        }
    }
}

impl Drop for OwnedMutex {
    fn drop(&mut self) {
        if self.locked {
            let _ = unsafe { ReleaseMutex(self.handle) };
        }
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

fn acquire_exclusive_lease() -> Result<OwnedMutex> {
    OwnedMutex::acquire(
        w!(r"Global\MacDock-Win.FanControl"),
        Some(w!(r"Local\MacDock-Win.FanControl")),
        0,
        "MacDock-Win already owns the fan controller.",
    )
}

fn acquire_isa_bus() -> Result<OwnedMutex> {
    OwnedMutex::acquire(
        w!(r"Global\Access_ISABUS.HTP.Method"),
        Some(w!(r"Local\Access_ISABUS.HTP.Method")),
        100,
        "ISA bus mutex is busy.",
    )
}

fn assert_no_fan_control_app() -> Result<()> {
    let sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    for process in sys.processes().values() {
        let name = process.name().to_string_lossy();
        if name.eq_ignore_ascii_case("FanControl.exe")
            || name.eq_ignore_ascii_case("FanControl.Service.exe")
            || name.eq_ignore_ascii_case("FanControl")
            || name.eq_ignore_ascii_case("FanControl.Service")
        {
            return Err("FanControl is running. Exit it before taking control of the fan.".into());
        }
    }
    Ok(())
}

struct IntelMsrReader {
    module: PawnIoModule,
    tj_max: f32,
}

impl IntelMsrReader {
    fn open() -> Result<Self> {
        #[cfg(target_arch = "x86_64")]
        {
            let cpuid = core::arch::x86_64::__cpuid(0);
            let mut vendor = [0u8; 12];
            vendor[0..4].copy_from_slice(&cpuid.ebx.to_le_bytes());
            vendor[4..8].copy_from_slice(&cpuid.edx.to_le_bytes());
            vendor[8..12].copy_from_slice(&cpuid.ecx.to_le_bytes());
            if &vendor != b"GenuineIntel" {
                return Err("Built-in CPU Package MSR reading requires an Intel CPU.".into());
            }
        }

        let module = PawnIoModule::load(INTEL_MSR_BLOB)?;
        let mut out = [0u64; 1];
        let tj_max = match module.execute("ioctl_read_msr", &[IA32_TEMPERATURE_TARGET], &mut out) {
            Ok(n) if n >= 1 => {
                let target = ((out[0] as u32 >> 16) & 0xFF) as f32;
                if target > 0.0 { target } else { 100.0 }
            }
            _ => 100.0,
        };
        Ok(Self { module, tj_max })
    }

    fn read_package_temp(&self) -> Option<f32> {
        let mut out = [0u64; 1];
        let n = self
            .module
            .execute("ioctl_read_msr", &[IA32_PACKAGE_THERM_STATUS], &mut out)
            .ok()?;
        if n == 0 {
            return None;
        }
        let eax = out[0] as u32;
        if (eax & 0x8000_0000) == 0 {
            return None;
        }
        let delta = ((eax >> 16) & 0x7F) as f32;
        let temp = self.tj_max - delta;
        (temp.is_finite() && temp > 0.0).then_some(temp)
    }
}

pub struct Nct6687dController {
    _lease: OwnedMutex,
    msr: IntelMsrReader,
    lpc: PawnIoModule,
    base_port: u16,
    saved_default: Option<(u8, u8)>,
}

impl Nct6687dController {
    pub fn open() -> Result<Self> {
        let lease = acquire_exclusive_lease()?;
        assert_no_fan_control_app()?;
        let msr = IntelMsrReader::open()?;
        let lpc = PawnIoModule::load(LPC_IO_BLOB)?;
        let base_port = Self::detect_base_port(&lpc)?;
        log::debug!("Opened built-in PawnIO NCT6687D controller at EC base 0x{base_port:X}");
        Ok(Self {
            _lease: lease,
            msr,
            lpc,
            base_port,
            saved_default: None,
        })
    }

    fn detect_base_port(lpc: &PawnIoModule) -> Result<u16> {
        let _guard = acquire_isa_bus()?;
        for (slot, reg_port) in [(0u64, 0x2Eu16), (1u64, 0x4Eu16)] {
            lpc.execute("ioctl_select_slot", &[slot], &mut [])?;
            lpc.pio_outb(reg_port, 0x87)?;
            lpc.pio_outb(reg_port, 0x87)?;
            let high = lpc.superio_inb(0x20)?;
            let low = lpc.superio_inb(0x21)?;
            let chip_id = (u16::from(high) << 8) | u16::from(low);
            if chip_id != NCT6687D_CHIP_ID {
                if chip_id != 0 && chip_id != 0xFFFF {
                    let _ = lpc.pio_outb(reg_port, 0xAA);
                }
                continue;
            }

            lpc.execute("ioctl_find_bars", &[], &mut [])?;
            lpc.superio_outb(0x07, NCT6687D_LDN_EC)?;
            let addr1 = lpc.superio_inw(0x60)?;
            thread::sleep(Duration::from_millis(1));
            let addr2 = lpc.superio_inw(0x60)?;
            lpc.pio_outb(reg_port, 0xAA)?;

            if addr1 != addr2 {
                return Err(format!(
                    "NCT6687D base address verification failed: 0x{addr1:X} != 0x{addr2:X}"
                )
                .into());
            }
            let mut base_port = addr1;
            if (base_port & 0x07) == 0x05 {
                base_port &= 0xFFF8;
            }
            if base_port < 0x0100 || (base_port & 0xF007) != 0 {
                return Err(format!("Invalid NCT6687D EC base port: 0x{base_port:X}").into());
            }
            return Ok(base_port);
        }
        Err("Nuvoton NCT6687D Super I/O chip not found.".into())
    }

    fn wait_ec_idle(&self) -> Result<bool> {
        let page_port = self.base_port + EC_PAGE_OFFSET;
        let deadline = Instant::now() + EC_WAIT_TIMEOUT;
        loop {
            if self.lpc.pio_inb(page_port)? == EC_IDLE_PAGE {
                return Ok(true);
            }
            if Instant::now() > deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn ec_read_byte(&self, addr: u16) -> Result<u8> {
        let page_port = self.base_port + EC_PAGE_OFFSET;
        let index_port = self.base_port + EC_INDEX_OFFSET;
        let data_port = self.base_port + EC_DATA_OFFSET;
        if !self.wait_ec_idle()? {
            self.lpc.pio_outb(page_port, EC_IDLE_PAGE)?;
        }
        self.lpc.pio_outb(page_port, (addr >> 8) as u8)?;
        self.lpc.pio_outb(index_port, addr as u8)?;
        let value = self.lpc.pio_inb(data_port)?;
        self.lpc.pio_outb(page_port, EC_IDLE_PAGE)?;
        Ok(value)
    }

    fn ec_write_byte(&self, addr: u16, value: u8) -> Result<()> {
        let page_port = self.base_port + EC_PAGE_OFFSET;
        let index_port = self.base_port + EC_INDEX_OFFSET;
        let data_port = self.base_port + EC_DATA_OFFSET;
        if !self.wait_ec_idle()? {
            self.lpc.pio_outb(page_port, EC_IDLE_PAGE)?;
        }
        self.lpc.pio_outb(page_port, (addr >> 8) as u8)?;
        self.lpc.pio_outb(index_port, addr as u8)?;
        self.lpc.pio_outb(data_port, value)?;
        self.lpc.pio_outb(page_port, EC_IDLE_PAGE)?;
        Ok(())
    }

    fn read_duty_percent_raw(&self) -> Result<f32> {
        let raw = self.ec_read_byte(FAN1_PWM_OUT)?;
        Ok((f64::from(raw) / 2.55).round() as f32)
    }
}

impl FanHardware for Nct6687dController {
    fn sample(&mut self) -> Result<Sample> {
        let temperature_c = self.msr.read_package_temp();
        let (rpm, duty_percent) = {
            let _guard = acquire_isa_bus()?;
            let hi = u16::from(self.ec_read_byte(FAN1_RPM_HI)?);
            let lo = u16::from(self.ec_read_byte(FAN1_RPM_LO)?);
            let duty = self.read_duty_percent_raw()?;
            (f32::from((hi << 8) | lo), duty)
        };
        Ok(Sample {
            temperature_c,
            rpm: Some(rpm),
            duty_percent: Some(duty_percent),
        })
    }

    fn set_duty(&mut self, mut duty: u8) -> Result<Sample> {
        if duty > 100 {
            return Err("PWM duty must be between 0 and 100.".into());
        }
        let temp = self.msr.read_package_temp();
        if temp.is_none_or(|t| t >= 85.0) {
            duty = 100;
        }
        let raw_cmd = (f32::from(duty) * 2.55) as u8;

        for _attempt in 0..WRITE_ATTEMPTS {
            assert_no_fan_control_app()?;
            {
                let _guard = acquire_isa_bus()?;
                if self.saved_default.is_none() {
                    let orig_mode = self.ec_read_byte(FAN_CTRL_MODE)? & FAN1_MODE_BIT;
                    let orig_cmd = self.ec_read_byte(FAN1_PWM_CMD)?;
                    self.saved_default = Some((orig_mode, orig_cmd));
                }
                self.ec_write_byte(FAN_PWM_REQ, REQ_START)?;
                thread::sleep(CMD_SETTLE_DELAY);
                let mode = self.ec_read_byte(FAN_CTRL_MODE)? | FAN1_MODE_BIT;
                self.ec_write_byte(FAN_CTRL_MODE, mode)?;
                self.ec_write_byte(FAN1_PWM_CMD, raw_cmd)?;
                self.ec_write_byte(FAN_PWM_REQ, REQ_DONE)?;
                thread::sleep(CMD_SETTLE_DELAY);
            }

            for _read in 0..READBACK_ATTEMPTS {
                thread::sleep(READBACK_DELAY);
                let measured = {
                    let _guard = acquire_isa_bus()?;
                    self.read_duty_percent_raw()?
                };
                if (0.0..=100.0).contains(&measured)
                    && (measured - f32::from(duty)).abs() <= PWM_TOLERANCE
                {
                    return self.sample();
                }
            }
        }
        self.sample()
    }

    fn restore(&mut self) -> Result<()> {
        let Some((orig_mode_bit, orig_cmd)) = self.saved_default.take() else {
            return Ok(());
        };
        let _guard = acquire_isa_bus()?;
        self.ec_write_byte(FAN_PWM_REQ, REQ_START)?;
        thread::sleep(CMD_SETTLE_DELAY);
        let mode =
            (self.ec_read_byte(FAN_CTRL_MODE)? & !FAN1_MODE_BIT) | (orig_mode_bit & FAN1_MODE_BIT);
        self.ec_write_byte(FAN_CTRL_MODE, mode)?;
        self.ec_write_byte(FAN1_PWM_CMD, orig_cmd)?;
        self.ec_write_byte(FAN_PWM_REQ, REQ_DONE)?;
        thread::sleep(CMD_SETTLE_DELAY);
        Ok(())
    }
}

impl Drop for Nct6687dController {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_pawnio_execute_input_packet_layout() {
        let packet = build_execute_input("ioctl_read_msr", &[0x1B1]);
        assert_eq!(packet.len(), 40);
        assert_eq!(&packet[..14], b"ioctl_read_msr");
        assert!(packet[14..32].iter().all(|&b| b == 0));
        assert_eq!(&packet[32..40], &0x1B1u64.to_le_bytes());
    }
}
