// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
use super::*;
use crate::sync::SyncCell;
use crate::{kprint, st};

static RSDP: SyncCell<u64> = SyncCell::new(0);
static SMBIOS: SyncCell<u64> = SyncCell::new(0);
static DTB: SyncCell<u64> = SyncCell::new(0);

pub fn rsdp() -> u64 {
    RSDP.load()
}

pub fn smbios() -> u64 {
    SMBIOS.load()
}

pub fn dtb() -> u64 {
    DTB.load()
}

pub fn init() {
    RSDP.store(0);
    SMBIOS.store(0);
    DTB.store(0);

    let Some(st_ref) = (unsafe { st().as_ref() }) else {
        return;
    };
    let count = st_ref.number_of_table_entries;
    let table = st_ref.configuration_table;
    if table.is_null() || count == 0 {
        return;
    }

    for i in 0..count {
        let entry = unsafe { &*table.add(i) };
        let guid = entry.vendor_guid;
        let value = entry.vendor_table as u64;

        if RSDP.load() == 0 && (guid == ACPI2_TABLE_GUID || guid == ACPI1_TABLE_GUID) {
            RSDP.store(value);
        } else if SMBIOS.load() == 0 && guid == SMBIOS_TABLE_GUID {
            SMBIOS.store(value);
        } else if DTB.load() == 0 && guid == DTB_TABLE_GUID {
            DTB.store(value);
        }
    }

    if RSDP.load() != 0 {
        kprint!("ACPI RSDP @ {:#x}\n", RSDP.load());
    }
    if SMBIOS.load() != 0 {
        kprint!("SMBIOS @ {:#x}\n", SMBIOS.load());
    }
    if DTB.load() != 0 {
        kprint!("DTB @ {:#x}\n", DTB.load());
    }
}
