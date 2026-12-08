//! Config se **device plan** derive karna.
//!
//! Ye measured QEMU argv ka mirror hai (teardown §6): sirf wahi devices jinhe
//! emulator ne really banaya tha. Plan ek data structure hai — koi QEMU string
//! nahi banati — taaki Phase 2 ka virtio layer isi plan ko consume kare aur
//! dono side ek hi sach par rahein.

use crate::avd::Ini;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceRole {
    System,
    Cache,
    Userdata,
    EncryptionKey,
    Vendor,
    SdCard,
}

impl DeviceRole {
    /// Guest me device name (`vda`..`vdf`) — order hi mapping hai.
    pub fn guest_name(self) -> &'static str {
        match self {
            DeviceRole::System => "vda",
            DeviceRole::Cache => "vdb",
            DeviceRole::Userdata => "vdc",
            DeviceRole::EncryptionKey => "vdd",
            DeviceRole::Vendor => "vde",
            DeviceRole::SdCard => "vdf",
        }
    }

    pub fn is_writable(self) -> bool {
        !matches!(self, DeviceRole::System | DeviceRole::Vendor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDevice {
    pub role: DeviceRole,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePlan {
    pub ram_mib: u32,
    pub vcpus: u32,
    pub block_devices: Vec<BlockDevice>,
    pub virtio_net: bool,
    pub virtio_wifi: bool,
    pub virtio_vsock: bool,
    pub virtio_console_pairs: u32,
    pub input_touch: u32,
    pub input_keyboard: bool,
    pub audio: bool,
    pub modem_serial: bool,
    pub bluetooth_serial: bool,
    pub notes: Vec<String>,
}

impl DevicePlan {
    /// `config.ini` ya `hardware-qemu.ini` se plan banao.
    /// Defaults wo hain jo real image ne dikhaye, guess nahi.
    pub fn derive(cfg: &Ini) -> Self {
        let ram_mib = cfg.get_u32("hw.ramSize").unwrap_or(2048);
        let vcpus = cfg.get_u32("hw.cpu.ncore").unwrap_or(2).clamp(1, 16);

        let mut block_devices = vec![
            BlockDevice { role: DeviceRole::System, read_only: true },
            BlockDevice { role: DeviceRole::Cache, read_only: false },
            BlockDevice { role: DeviceRole::Userdata, read_only: false },
            BlockDevice { role: DeviceRole::EncryptionKey, read_only: false },
            BlockDevice { role: DeviceRole::Vendor, read_only: true },
        ];
        let mut notes = Vec::new();
        if cfg.get_bool("hw.sdCard").unwrap_or(false) {
            block_devices.push(BlockDevice { role: DeviceRole::SdCard, read_only: false });
        } else {
            notes.push("sdcard device omitted: hw.sdCard=false".into());
        }

        let modem_serial = cfg.get_bool("hw.gsmModem").unwrap_or(false);
        let audio = cfg.get_bool("hw.audioOutput").unwrap_or(false);
        let bluetooth_serial = cfg.get_bool("hw.bluetooth").unwrap_or(false);

        if modem_serial {
            notes.push("modem serial port is analysis noise; keep it off in the stripped build".into());
        }
        if bluetooth_serial {
            notes.push("bluetooth serial port is analysis noise; keep it off in the stripped build".into());
        }

        Self {
            ram_mib,
            vcpus,
            block_devices,
            virtio_net: true,
            virtio_wifi: true,
            virtio_vsock: true,
            // Measured argv me hvc0/hvc1 dono the, lekin dono `chardev null` par the.
            virtio_console_pairs: 1,
            input_touch: 1,
            input_keyboard: true,
            audio,
            modem_serial,
            bluetooth_serial,
            notes,
        }
    }

    pub fn total_ram_bytes(&self) -> u64 {
        self.ram_mib as u64 * 1024 * 1024
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_from_measured_avd_config() {
        let cfg = Ini::parse(
            "hw.ramSize=4096\nhw.cpu.ncore=4\nhw.sdCard=yes\nhw.gsmModem=yes\nhw.audioOutput=yes\n",
        );
        let plan = DevicePlan::derive(&cfg);
        assert_eq!(plan.ram_mib, 4096);
        assert_eq!(plan.vcpus, 4);
        assert_eq!(plan.block_devices.len(), 6);
        assert_eq!(plan.block_devices[5].role.guest_name(), "vdf");
        assert!(plan.block_devices[0].read_only);
        assert!(!plan.block_devices[2].read_only);
        assert!(plan.modem_serial);
        assert!(plan.total_ram_bytes() == 4 * 1024 * 1024 * 1024);
    }

    #[test]
    fn clamps_insane_cpu_counts() {
        let cfg = Ini::parse("hw.cpu.ncore=999");
        assert_eq!(DevicePlan::derive(&cfg).vcpus, 16);
    }
}
