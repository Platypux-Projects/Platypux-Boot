// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 PlatypuxOS contributors
//!
//! 挑一个能用的显示输出。
//!
//! 顺序是「先问固件，再自己动手」：有 GOP 就用 GOP（固件已经把模式、像素
//! 格式都调好了）；没有 GOP 才去驱动 virtio-gpu。手工指定 `gpu = virtio`
//! 会跳过第一问，用于排查我们自己的驱动、或者固件那份驱动有问题的时候。
//!
//! 两条路的产物是同一个 `Fb`，`term` 不需要知道背后是哪种显卡。

use super::{gop, virtio};
use crate::config::{PB_GPU_GOP, PB_GPU_VIRTIO};

/// 拿到帧缓冲返回 true。`mode` 取 `config::PB_GPU_*`。
pub fn init(mode: u8) -> bool {
    match mode {
        PB_GPU_VIRTIO => match virtio::init() {
            Some(fb) => {
                gop::adopt(fb);
                true
            }
            // 指定了 virtio 但这台机器上没有，退回 GOP，别让用户
            // 因为一个显示开关就看不到开机信息。
            None => gop::init(),
        },
        PB_GPU_GOP => gop::init(),
        // 其余一律当 `PB_GPU_AUTO`（含配置里写错的值）：先问固件。
        _ => {
            if gop::init() {
                true
            } else if let Some(fb) = virtio::init() {
                gop::adopt(fb);
                true
            } else {
                false
            }
        }
    }
}

/// 显示设备的一句话描述，打在启动横幅里。
pub fn name() -> &'static str {
    if virtio::active() {
        "virtio-gpu (self-hosted)"
    } else {
        "GOP"
    }
}

/// 这一版画面画完了。只有 virtio-gpu 需要额外提交，GOP 是直接写显存。
pub fn present() {
    virtio::present();
}

pub fn mark_dirty() {
    virtio::mark_dirty();
}

/// 标记帧缓冲上一块矩形变了。`gfx` 的绘制原语都走这里，`present` 按块提交，
/// 局部重画就只传那一小块。
pub fn mark_dirty_rect(x: i32, y: i32, w: i32, h: i32) {
    virtio::mark_dirty_rect(x, y, w, h);
}
