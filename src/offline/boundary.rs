//! Only the disposable replay worker may initialize the client. Never open a live game.
use super::ffi::wide;
use anyhow::{Context, Result, ensure};
use std::mem::size_of;
use std::ptr::null;
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_NO_MORE_FILES, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE,
    },
    NetworkManagement::IpHelper::{GetExtendedTcpTable, GetExtendedUdpTable},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::CreateMutexW,
    },
};

pub(super) struct Guard(HANDLE);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
impl Guard {
    pub fn acquire() -> Result<Self> {
        closed()?;
        let handle =
            unsafe { CreateMutexW(null(), 0, wide(r"Local\ReplayLab.NativeClient").as_ptr()) };
        let code = unsafe { GetLastError() };
        ensure!(!handle.is_null(), "Cannot reserve the renderer");
        let guard = Self(handle);
        ensure!(
            code != ERROR_ALREADY_EXISTS,
            "Another ReplayLab client is active"
        );
        Ok(guard)
    }
}

pub(super) fn closed() -> Result<()> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    ensure!(
        snapshot != INVALID_HANDLE_VALUE,
        "Cannot check whether the game is closed"
    );
    let _guard = Guard(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    ensure!(
        unsafe { Process32FirstW(snapshot, &mut entry) } != 0,
        "Cannot check whether the game is closed"
    );
    loop {
        let end = entry
            .szExeFile
            .iter()
            .position(|&n| n == 0)
            .context("Unexpected process name")?;
        ensure!(
            !String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("deadlock.exe"),
            "Close Deadlock before offline capture"
        );
        if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
            ensure!(
                unsafe { GetLastError() } == ERROR_NO_MORE_FILES,
                "Incomplete check of running apps"
            );
            return Ok(());
        }
    }
}

pub(super) struct Offline {
    buffer: Vec<u32>,
    pub checks: usize,
}
impl Offline {
    pub fn new() -> Result<Self> {
        let mut this = Self {
            buffer: vec![0; 1 << 18],
            checks: 0,
        };
        this.check()?;
        Ok(this)
    }
    pub fn check(&mut self) -> Result<()> {
        self.offline()?;
        self.checks += 1;
        Ok(())
    }
    pub fn offline(&mut self) -> Result<()> {
        for (tcp, af, stride, pid) in [
            (false, 2, 3, 2),
            (false, 23, 7, 6),
            (true, 2, 6, 5),
            (true, 23, 14, 13),
        ] {
            let mut size = (self.buffer.len() * 4) as u32;
            let table = self.buffer.as_mut_ptr().cast();
            let result = unsafe {
                if tcp {
                    GetExtendedTcpTable(table, &mut size, 0, af, 5, 0)
                } else {
                    GetExtendedUdpTable(table, &mut size, 0, af, 1, 0)
                }
            };
            let n = self.buffer[0] as usize;
            ensure!(
                result == 0
                    && size >= 4
                    && size as usize <= 4 * self.buffer.len()
                    && n * stride < size as usize / 4,
                "Cannot confirm offline playback"
            );
            if (0..n).any(|i| self.buffer[1 + i * stride + pid] == std::process::id()) {
                let _ = std::fs::File::create_new("offline-stop");
                std::process::exit(51);
            }
        }
        Ok(())
    }
}
