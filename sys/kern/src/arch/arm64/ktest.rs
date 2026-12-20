// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// In-kernel tests of the arm64 port: none yet.  The framework is
// lib/ktest.rs; a port provides `TESTS` (possibly empty) and the runner
// appends it.  First candidates: `clock::now_ns` monotonicity and
// `rtc::from_unix` on known timestamps.

use crate::lib::ktest::Test;

pub const TESTS: &[Test] = &[];
