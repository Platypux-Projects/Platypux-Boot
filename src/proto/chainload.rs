// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 链式加载：把控制权交给另一个 `.EFI`（Windows Boot Manager、别的引导器、
//! 固件自带的 shell 都行），而不是把内核塞进内存再跳过去。
//!
//! 验签由固件负责：Secure Boot 开着时，`LoadImage` 自己就会拿 `db` 去验
//! 被加载镜像的签名，过不了就直接失败，我们这边什么都不用做。

use crate::config::Entry;
use crate::efi::image;
use crate::efi::{failed, EfiStatus};
use crate::kprint;

pub fn boot(entry: &Entry) -> EfiStatus {
    let path = entry.kernel.as_str();
    kprint!("Chainloading {}\n", path);

    let handle = match image::load(path) {
        Ok(h) => h,
        Err(st) => crate::fatal!("LoadImage({}) failed: {:#x}", path, st),
    };

    let st = image::start(handle);
    if failed(st) {
        kprint!("{} exited with status {:#x}\n", path, st);
    } else {
        kprint!("{} returned to the boot menu\n", path);
    }
    st
}
