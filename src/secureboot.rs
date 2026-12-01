// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
// UEFI 安全启动状态与验签策略。
//
// 固件是不是真的在强制校验 PE 签名，只有 `SecureBoot` 变量说了算。它和
// `SetupMode` 都是全局变量（EFI_GLOBAL_VARIABLE），各一个字节。引导器读它们
// 只为了两件事：一是在屏幕上把状态说清楚，二是决定没签名/签名坏了要不要放行。

use crate::config::{PB_VERIFY_OFF, PB_VERIFY_ON};
use crate::efi::{self, Char16, Guid};
use crate::keys::Trusted;
use crate::kprint;
use crate::sync::SyncCell;

pub const EFI_GLOBAL_VARIABLE: Guid = Guid::new(
    0x8be4df61,
    0x93ca,
    0x11d2,
    [0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c],
);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `verify=off`：完全不算哈希，只看一眼固件状态。
    Off,
    /// 固件没开安全启动：有签名就必须验过，没签名只记一行日志。
    Lenient,
    /// 固件开了安全启动，或 `verify=on`：没有有效签名就不许启动。
    Enforce,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Lenient => "lenient",
            Self::Enforce => "enforce",
        }
    }
}

#[derive(Clone, Copy)]
pub struct State {
    pub secure_boot: bool,
    pub setup_mode: bool,
    pub mode: Mode,
    pub trusted: usize,
}

impl State {
    const fn none() -> Self {
        Self {
            secure_boot: false,
            setup_mode: false,
            mode: Mode::Off,
            trusted: 0,
        }
    }
}

static STATE: SyncCell<State> = SyncCell::new(State::none());

pub fn state() -> State {
    STATE.load()
}

/// 读一个字节的全局变量。变量不存在时返回 None（老固件上 `SecureBoot`
/// 确实可能缺席，按规范等同于关闭）。
fn get_u8(name: &str) -> Option<u8> {
    let rts = unsafe { crate::rt().as_ref() }?;
    let get_variable = rts.get_variable;

    let mut wide = [0u16; 32];
    if name.len() + 1 > wide.len() {
        return None;
    }
    for (i, b) in name.bytes().enumerate() {
        wide[i] = b as Char16;
    }

    let mut guid = EFI_GLOBAL_VARIABLE;
    let mut attr: u32 = 0;
    let mut size: usize = 1;
    let mut value: u8 = 0;
    let status = unsafe {
        get_variable(
            wide.as_mut_ptr(),
            &mut guid,
            &mut attr,
            &mut size,
            &mut value as *mut u8 as *mut core::ffi::c_void,
        )
    };
    if efi::failed(status) || size == 0 {
        None
    } else {
        Some(value)
    }
}

pub fn secure_boot_enabled() -> bool {
    get_u8("SecureBoot").unwrap_or(0) != 0
}

pub fn setup_mode() -> bool {
    get_u8("SetupMode").unwrap_or(0) != 0
}

/// `verify` 来自 boot.cfg 的全局配置，见 config.rs 的 `PB_VERIFY_*`。
pub fn init(verify: u8) -> State {
    let secure_boot = secure_boot_enabled();
    let setup_mode = setup_mode();
    let trusted = Trusted::builtin().count();

    let mode = match verify {
        PB_VERIFY_OFF => Mode::Off,
        PB_VERIFY_ON => Mode::Enforce,
        _ => {
            if secure_boot {
                Mode::Enforce
            } else {
                Mode::Lenient
            }
        }
    };

    let st = State {
        secure_boot,
        setup_mode,
        mode,
        trusted,
    };
    STATE.store(st);

    kprint!(
        "Secure Boot: {}, setup mode: {}, verify: {} ({} trusted key{})\n",
        if secure_boot { "on" } else { "off" },
        if setup_mode { "on" } else { "off" },
        mode.name(),
        trusted,
        if trusted == 1 { "" } else { "s" }
    );

    if mode == Mode::Enforce && trusted == 0 {
        kprint!("Secure Boot: no trusted key compiled in, every image will be refused\n");
    }
    if mode == Mode::Enforce && setup_mode {
        kprint!("Secure Boot: platform is in setup mode, signature checks are pointless\n");
    }

    st
}
