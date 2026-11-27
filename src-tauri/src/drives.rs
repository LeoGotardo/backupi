//! Lists removable drives that are safe to write. Never lists the system disk.

use serde::Serialize;
use std::process::Command;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Drive {
    pub path: String,
    pub name: String,
    pub size: u64,
    /// Linux: every mountpoint below this disk (partitions, LUKS, LVM), to unmount.
    pub mounts: Vec<String>,
    /// Windows: drive letters of its volumes, to lock.
    pub letters: String,
}

fn run(cmd: &mut Command) -> Result<serde_json::Value, String> {
    let out = cmd.output().map_err(|e| tr!("listando cartões: {e}", "listing cards: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(tr!("listando cartões: {}", "listing cards: {}", msg.trim()));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| tr!("listando cartões: {e}", "listing cards: {e}"))
}

#[cfg(target_os = "linux")]
pub fn list() -> Result<Vec<Drive>, String> {
    let v = run(Command::new("lsblk").args(["-J", "-b", "-o", "PATH,SIZE,MODEL,TRAN,RM,HOTPLUG,TYPE,MOUNTPOINTS"]))?;
    Ok(parse_lsblk(&v))
}

#[cfg(target_os = "linux")]
fn parse_lsblk(v: &serde_json::Value) -> Vec<Drive> {
    use serde_json::Value;
    // Older lsblk prints "1"/"0" instead of booleans.
    let truthy = |v: &Value| v.as_bool().unwrap_or(v.as_str() == Some("1"));
    fn mounts(n: &Value, out: &mut Vec<String>) {
        for m in n["mountpoints"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            out.push(m.to_string());
        }
        for c in n["children"].as_array().into_iter().flatten() {
            mounts(c, out);
        }
    }
    const SYSTEM: [&str; 6] = ["/", "/boot", "/boot/efi", "/home", "/usr", "[SWAP]"];
    let mut drives = vec![];
    for d in v["blockdevices"].as_array().into_iter().flatten() {
        let path = d["path"].as_str().unwrap_or_default();
        let size = d["size"].as_u64().or_else(|| d["size"].as_str()?.parse().ok()).unwrap_or(0);
        let removable = truthy(&d["rm"]) || truthy(&d["hotplug"]) || d["tran"] == "usb" || path.starts_with("/dev/mmcblk");
        if d["type"] != "disk" || size == 0 || !removable {
            continue;
        }
        let mut m = vec![];
        mounts(d, &mut m);
        if m.iter().any(|m| SYSTEM.contains(&m.as_str())) {
            continue;
        }
        let model = d["model"].as_str().unwrap_or_default().trim();
        let name = match model {
            "" if path.starts_with("/dev/mmcblk") => tr!("Cartão SD", "SD card"),
            "" => tr!("Disco removível", "Removable disk"),
            m => m.to_string(),
        };
        drives.push(Drive { path: path.into(), name, size, mounts: m, letters: String::new() });
    }
    drives
}

#[cfg(windows)]
pub fn list() -> Result<Vec<Drive>, String> {
    use std::os::windows::process::CommandExt;
    const PS: &str = "$d = @(Get-Disk | Where-Object { $_.BusType -in 'USB','SD','MMC' -and -not $_.IsSystem -and -not $_.IsBoot -and $_.Size -gt 0 } | ForEach-Object { [pscustomobject]@{ n = $_.Number; name = $_.FriendlyName; size = [uint64]$_.Size; letters = ((Get-Partition -DiskNumber $_.Number -ErrorAction SilentlyContinue | Where-Object DriveLetter).DriveLetter -join '') } }); ConvertTo-Json -InputObject $d -Compress";
    let v = run(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", PS]).creation_flags(0x0800_0000))?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|d| Drive {
            path: format!(r"\\.\PhysicalDrive{}", d["n"].as_u64().unwrap_or(u64::MAX)),
            name: d["name"].as_str().map_or_else(|| tr!("Cartão", "Card"), |n| n.trim().to_string()),
            size: d["size"].as_u64().unwrap_or(0),
            mounts: vec![],
            letters: d["letters"].as_str().unwrap_or_default().to_string(),
        })
        .collect())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn lists_sd_and_usb_but_never_the_system_disk() {
        let v = serde_json::json!({"blockdevices": [
            // removable USB disk whose child LUKS volume holds "/": system, must be hidden
            {"path":"/dev/sda","size":500107862016u64,"model":"Ext SSD","tran":"usb","rm":false,"hotplug":true,"type":"disk","mountpoints":[null],
             "children":[{"path":"/dev/sda1","mountpoints":[null],"children":[{"path":"/dev/mapper/root","mountpoints":["/"]}]}]},
            {"path":"/dev/nvme0n1","size":256060514304u64,"model":"NVMe","tran":"nvme","rm":false,"hotplug":false,"type":"disk","mountpoints":[null]},
            {"path":"/dev/mmcblk0","size":31914983424u64,"model":null,"tran":null,"rm":false,"hotplug":false,"type":"disk","mountpoints":[null],
             "children":[{"path":"/dev/mmcblk0p1","mountpoints":["/media/u/bootfs"]},{"path":"/dev/mmcblk0p2","mountpoints":["/media/u/rootfs"]}]},
            {"path":"/dev/sdb","size":"0","model":"Reader","tran":"usb","rm":"1","hotplug":"1","type":"disk","mountpoints":[null]},
            {"path":"/dev/loop0","size":4096,"model":null,"tran":null,"rm":false,"hotplug":false,"type":"loop","mountpoints":["/snap/x"]}
        ]});
        let d = parse_lsblk(&v);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].path, "/dev/mmcblk0");
        assert_eq!(d[0].name, "Cartão SD");
        assert_eq!(d[0].mounts, vec!["/media/u/bootfs", "/media/u/rootfs"]);
    }
}
