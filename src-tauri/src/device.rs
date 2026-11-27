//! Opens a card for exclusive raw access. A regular file is opened as-is (used by tests).

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom};
use std::path::Path;

pub struct Device {
    pub file: File,
    pub size: u64,
    is_file: bool,
    // Windows volume locks: must stay alive until after verify.
    _locks: Vec<File>,
}

pub fn open(path: &str, mounts: &[String], letters: &str, write: bool) -> Result<Device, String> {
    if Path::new(path).is_file() {
        let mut file = OpenOptions::new().read(true).write(write).open(path).map_err(|e| format!("{path}: {e}"))?;
        let size = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        return Ok(Device { file, size, is_file: true, _locks: vec![] });
    }
    platform::open(path, mounts, letters, write)
}

impl Device {
    /// Drops cached pages so verify reads the card, not RAM.
    pub fn flush_cache(&self) {
        if !self.is_file {
            platform::flush_cache(&self.file);
        }
    }

    /// Asks the OS to re-read the new partition table.
    pub fn rescan(&self) {
        if !self.is_file {
            platform::rescan(&self.file);
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::Command;

    pub fn open(path: &str, mounts: &[String], _letters: &str, write: bool) -> Result<Device, String> {
        let mut mounts = mounts.to_vec();
        mounts.sort_by_key(|m| std::cmp::Reverse(m.len())); // nested mounts first
        for m in &mounts {
            let _ = Command::new("umount").arg(m).status();
        }
        // O_EXCL on the whole disk: the kernel refuses to mount its partitions while we hold it.
        let mut file = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_EXCL)
            .open(path)
            .map_err(|e| match e.raw_os_error() {
                Some(libc::EBUSY) => tr!(
                    "o cartão está em uso (volume cifrado/LVM aberto ou partição montada): trave ou ejete antes",
                    "the card is in use (encrypted/LVM volume open or partition mounted): lock or eject it first"
                ),
                _ => tr!("não consegui abrir {path}: {e}", "could not open {path}: {e}"),
            })?;
        let size = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        Ok(Device { file, size, is_file: false, _locks: vec![] })
    }

    pub fn flush_cache(f: &File) {
        unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }

    pub fn rescan(f: &File) {
        const BLKRRPART: libc::c_ulong = 0x125F; // _IO(0x12, 95)
        unsafe { libc::ioctl(f.as_raw_fd(), BLKRRPART as _) };
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO,
        IOCTL_DISK_UPDATE_PROPERTIES,
    };

    const SHARE_RW: u32 = 0x1 | 0x2; // FILE_SHARE_READ | FILE_SHARE_WRITE

    fn ioctl(f: &File, code: u32, out: *mut core::ffi::c_void, out_len: u32) -> bool {
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(f.as_raw_handle() as _, code, std::ptr::null(), 0, out, out_len, &mut ret, std::ptr::null_mut()) != 0
        }
    }

    fn open_rw(path: &str, write: bool) -> std::io::Result<File> {
        OpenOptions::new().read(true).write(write).share_mode(SHARE_RW).open(path)
    }

    pub fn open(path: &str, _mounts: &[String], letters: &str, write: bool) -> Result<Device, String> {
        let mut locks = vec![];
        if write {
            for c in letters.chars() {
                let v = open_rw(&format!(r"\\.\{c}:"), true).map_err(|e| tr!("unidade {c}: {e}", "drive {c}: {e}"))?;
                if !ioctl(&v, FSCTL_LOCK_VOLUME, std::ptr::null_mut(), 0) {
                    return Err(tr!(
                        "não consegui travar a unidade {c}: feche janelas e arquivos abertos nela",
                        "could not lock drive {c}: close windows and files open on it"
                    ));
                }
                ioctl(&v, FSCTL_DISMOUNT_VOLUME, std::ptr::null_mut(), 0);
                locks.push(v);
            }
        }
        let file = open_rw(path, write).map_err(|e| tr!("não consegui abrir {path}: {e}", "could not open {path}: {e}"))?;
        let mut info = GET_LENGTH_INFORMATION { Length: 0 };
        if !ioctl(&file, IOCTL_DISK_GET_LENGTH_INFO, &mut info as *mut _ as _, size_of::<GET_LENGTH_INFORMATION>() as u32) {
            return Err(tr!("não consegui ler o tamanho de {path}", "could not read the size of {path}"));
        }
        Ok(Device { file, size: info.Length as u64, is_file: false, _locks: locks })
    }

    pub fn flush_cache(_f: &File) {} // raw disk handles are not cached

    pub fn rescan(f: &File) {
        ioctl(f, IOCTL_DISK_UPDATE_PROPERTIES, std::ptr::null_mut(), 0);
    }
}
