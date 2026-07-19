// Copyright (c) 2024 Linaro LTD
// SPDX-License-Identifier: Apache-2.0

#![no_std]
// Sigh. The check config system requires that the compiler be told what possible config values
// there might be.  This is completely impossible with both Kconfig and the DT configs, since the
// whole point is that we likely need to check for configs that aren't otherwise present in the
// build.  So, this is just always necessary.
#![allow(unexpected_cfgs)]

use log::warn;

#[no_mangle]
extern "C" fn rust_main() {
    // SAFETY: `rust_main` is the single startup entrypoint, so the logger is
    // initialized before any concurrent Rust code can run.
    unsafe {
        zephyr::set_logger().unwrap();
    }

    warn!("Starting blinky");

    do_blink();
}

#[cfg(dt = "aliases::led0")]
fn do_blink() {
    use zephyr::raw::ZR_GPIO_OUTPUT_ACTIVE;
    use zephyr::time::{sleep, Duration};

    warn!("Inside of blinky");

    let mut led0 = zephyr::devicetree::aliases::led0::get_instance().unwrap();
    let duration = Duration::millis_at_least(500);

    if !led0.is_ready() {
        warn!("LED is not ready");
        loop {
            sleep(duration);
        }
    }

    led0.configure(ZR_GPIO_OUTPUT_ACTIVE);
    loop {
        led0.toggle_pin();
        sleep(duration);
    }
}

#[cfg(not(dt = "aliases::led0"))]
fn do_blink() {
    warn!("No leds configured");
    loop {
        zephyr::time::sleep(zephyr::time::Duration::millis_at_least(1000));
    }
}
