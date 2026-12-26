// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Module sources compiled into the kernel, for a port without a loader or with
// CONFIG_VIRTIO_NET=y.

#[path = "../../../modules/kmod.rs"]
pub mod kmod;
#[path = "../../../modules/virtio_net/driver.rs"]
pub mod virtio_net;
