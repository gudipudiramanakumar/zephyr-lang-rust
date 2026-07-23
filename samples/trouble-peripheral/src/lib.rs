// Copyright (c) 2026
// SPDX-License-Identifier: Apache-2.0

#![no_std]

use bt_hci::{
    cmd::{controller_baseband::Reset, SyncCmd},
    controller::{Controller as HciController, ExternalController},
};
use core::ffi::c_void;
use embassy_futures::join::{join, join3};
use embassy_futures::select::{select, Either};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use static_cell::StaticCell;
use trouble_host::prelude::*;
use zephyr::bluetooth::hci_raw::HciRawTransport;
use zephyr::embassy::Executor;

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2;
const HCI_RX_THREAD_STACK_SIZE: usize = 2048;
const EXECUTOR_THREAD_STACK_SIZE: usize = 6144;
// The EFR32 controller reports one HCI command credit. Match that in the
// external-controller slot count so command completion state is never shared
// across unused slots during startup.
type Controller = ExternalController<&'static HciRawTransport, 1>;

#[gatt_server]
struct Server {
    #[allow(dead_code)]
    rust_service: RustService,
}

#[gatt_service(uuid = "12345678-9abc-4def-8123-456789abcdef")]
struct RustService {
    #[characteristic(uuid = "12345679-9abc-4def-8123-456789abcdef", read, write, notify)]
    message: [u8; 20],
}

static EXECUTOR: StaticCell<Executor> = StaticCell::new();
static SERVER: StaticCell<Server<'static>> = StaticCell::new();
static RESOURCES: StaticCell<
    HostResources<Controller, DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX>,
> = StaticCell::new();
static ADVERTISING_GATE: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static TX_START: Signal<CriticalSectionRawMutex, ()> = Signal::new();

zephyr::kobj_define! {
    static HCI_RX_THREAD: StaticThread;
    static HCI_RX_STACK: ThreadStack<HCI_RX_THREAD_STACK_SIZE>;
    static EXECUTOR_THREAD: StaticThread;
    static EXECUTOR_STACK: ThreadStack<EXECUTOR_THREAD_STACK_SIZE>;
    static ADVERTISING_GATE_THREAD: StaticThread;
    static ADVERTISING_GATE_STACK: ThreadStack<1024>;
}

#[no_mangle]
extern "C" fn rust_main() {
    zephyr::printkln!("rust trouble: entered rust_main");
    // SAFETY: Zephyr initializes the UART console before invoking Rust.
    if unsafe { zephyr::set_logger() }.is_err() {
        zephyr::printkln!("rust trouble: logger setup failed");
        return;
    }
    zephyr::printkln!("rust trouble: logger installed");
    let mut thread = EXECUTOR_THREAD
        .init_once(EXECUTOR_STACK.init_once(()).unwrap())
        .unwrap();
    // Keep the polling executor below the EFR32 controller threads and the
    // RAW FIFO forwarder. This lets controller work run while async tasks are
    // idle on HCI responses.
    thread.set_priority(6);
    // SAFETY: the entrypoint owns the process-wide executor and receives no
    // borrowed state through Zephyr's raw thread arguments.
    unsafe {
        thread.simple_spawn(
            Some(executor_thread),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
}

unsafe extern "C" fn hci_rx_thread(_: *mut c_void, _: *mut c_void, _: *mut c_void) {
    HciRawTransport::run_enabled_rx_blocking()
}

unsafe extern "C" fn executor_thread(_: *mut c_void, _: *mut c_void, _: *mut c_void) {
    let executor = EXECUTOR.init(Executor::new());
    executor.run(|spawner| spawner.spawn(main()).unwrap())
}

unsafe extern "C" fn advertising_gate_thread(_: *mut c_void, _: *mut c_void, _: *mut c_void) {
    zephyr::time::sleep(zephyr::time::Duration::millis(1_000));
    ADVERTISING_GATE.signal(());
}

#[embassy_executor::task]
async fn main() {
    let transport = match HciRawTransport::enable() {
        Ok(transport) => transport,
        Err(error) => {
            zephyr::printkln!("rust trouble: HCI RAW enable failed: {:?}", error);
            return;
        }
    };
    zephyr::printkln!("rust trouble: HCI RAW enabled");

    // The EFR32 controller completes its lower-layer startup asynchronously
    // after bt_enable_raw() returns. Give it a bounded settle window before
    // trouble-host issues its mandatory first Reset command.
    zephyr::time::sleep(zephyr::time::Duration::millis(25));
    zephyr::printkln!("rust trouble: controller ready window elapsed");
    if let Err(error) = transport.reset_for_external_host() {
        zephyr::printkln!("rust trouble: controller startup reset failed: {:?}", error);
        return;
    }
    zephyr::printkln!("rust trouble: controller startup reset completed");
    // EFR32 needs a short post-reset recovery window before it accepts the
    // first LE controller command.
    zephyr::time::sleep(zephyr::time::Duration::millis(100));
    zephyr::printkln!("rust trouble: controller post-reset window elapsed");
    zephyr::printkln!("rust trouble: probing HCI Set Event Mask");
    if let Err(error) = transport.probe_set_event_mask() {
        zephyr::printkln!("rust trouble: HCI Set Event Mask probe failed: {:?}", error);
        return;
    }
    zephyr::printkln!("rust trouble: HCI Set Event Mask probe completed");

    let mut rx_thread = HCI_RX_THREAD
        .init_once(HCI_RX_STACK.init_once(()).unwrap())
        .unwrap();
    rx_thread.set_priority(5);
    // SAFETY: this fixed entrypoint uses only HciRawTransport's process-wide
    // static RAW channel, which has been enabled immediately above.
    unsafe {
        rx_thread.simple_spawn(
            Some(hci_rx_thread),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }
    zephyr::printkln!("rust trouble: HCI RX thread spawned");
    zephyr::printkln!("rust trouble: probing async HCI Set Event Mask");
    if let Err(error) = transport.probe_set_event_mask_async().await {
        zephyr::printkln!(
            "rust trouble: async HCI Set Event Mask probe failed: {:?}",
            error
        );
        return;
    }
    zephyr::printkln!("rust trouble: async HCI Set Event Mask probe completed");
    if !probe_external_controller_reset(transport).await {
        return;
    }
    // The EFR32 HCI controller reports Command Complete before its reset
    // recovery has fully quiesced. Leave a bounded settle window before the
    // host begins its own initialization command sequence.
    zephyr::time::sleep(zephyr::time::Duration::millis(150));
    zephyr::printkln!("rust trouble: controller final settle window elapsed");

    let resources = RESOURCES.init(HostResources::new());
    zephyr::printkln!("rust trouble: host resources initialized");
    // Use the EFR32's provisioned public address. Static-random-address setup
    // is optional for a peripheral and is not required for advertising.
    let stack = trouble_host::new(ExternalController::new(transport), resources).build();
    zephyr::printkln!("rust trouble: host stack built");
    let runner = stack.runner();
    let mut peripheral = stack.peripheral();
    let server = SERVER.init(
        Server::new_with_config(GapConfig::Peripheral(PeripheralConfig {
            name: "Rust Trouble",
            appearance: &appearance::UNKNOWN,
        }))
        .unwrap(),
    );
    zephyr::printkln!("rust trouble: GATT server initialized");

    let mut gate_thread = ADVERTISING_GATE_THREAD
        .init_once(ADVERTISING_GATE_STACK.init_once(()).unwrap())
        .unwrap();
    gate_thread.set_priority(6);
    // SAFETY: the fixed gate thread only signals the static advertising gate.
    unsafe {
        gate_thread.simple_spawn(
            Some(advertising_gate_thread),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
    }

    zephyr::printkln!("rust trouble: starting host and peripheral tasks");
    join(host_task(runner), async {
        // `Peripheral::advertise()` can reserve an HCI command slot before the
        // control runner initializes the host. Keep it out of the startup
        // sequence until the EFR32 controller has completed that work.
        ADVERTISING_GATE.wait().await;
        zephyr::printkln!("rust trouble: advertising task released");
        loop {
            match advertise(&mut peripheral, server).await {
                Ok(connection) => {
                    zephyr::printkln!("rust trouble: connected");
                    gatt_events(&connection, server).await;
                }
                Err(error) => zephyr::printkln!("rust trouble: advertise error: {:?}", error),
            }
        }
    })
    .await;
}

async fn probe_external_controller_reset(transport: &'static HciRawTransport) -> bool {
    let controller = ExternalController::<&HciRawTransport, 1>::new(transport);
    let mut packet = [0u8; 258];
    zephyr::printkln!("rust trouble: probing ExternalController Reset");

    let receiver = async {
        loop {
            HciController::read(&controller, &mut packet).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), zephyr::bluetooth::hci_raw::Error>(())
    };
    let reset_command = Reset::new();
    let reset = reset_command.exec(&controller);

    match select(receiver, reset).await {
        Either::First(Ok(())) => {
            zephyr::printkln!("rust trouble: ExternalController receiver exited unexpectedly");
            false
        }
        Either::First(Err(error)) => {
            zephyr::printkln!("rust trouble: ExternalController receiver failed: {:?}", error);
            false
        }
        Either::Second(Ok(())) => {
            zephyr::printkln!("rust trouble: ExternalController Reset completed");
            true
        }
        Either::Second(Err(error)) => {
            zephyr::printkln!("rust trouble: ExternalController Reset failed: {:?}", error);
            false
        }
    }
}

async fn host_task(runner: Runner<'_, Controller, DefaultPacketPool>) {
    zephyr::printkln!("rust trouble: split host runners started");
    let (mut rx, mut control, tx) = runner.split();
    let (rx_result, control_result, tx_result) = join3(rx.run(), control.run(), delayed_tx(tx)).await;
    zephyr::printkln!("rust trouble: RX runner exited: {:?}", rx_result);
    zephyr::printkln!("rust trouble: control runner exited: {:?}", control_result);
    zephyr::printkln!("rust trouble: TX runner exited: {:?}", tx_result);
}

async fn delayed_tx(
    mut tx: TxRunner<'_, Controller, DefaultPacketPool>,
) -> Result<(), BleHostError<zephyr::bluetooth::hci_raw::Error>> {
    TX_START.wait().await;
    zephyr::printkln!("rust trouble: TX runner started");
    tx.run().await
}

async fn advertise<'a>(
    peripheral: &mut Peripheral<'a, Controller, DefaultPacketPool>,
    server: &'static Server<'static>,
) -> Result<
    GattConnection<'a, 'a, DefaultPacketPool>,
    BleHostError<zephyr::bluetooth::hci_raw::Error>,
> {
    let mut data = [0; 31];
    let len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteLocalName(b"Rust Trouble"),
        ],
        &mut data,
    )?;
    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &data[..len],
                scan_data: &[],
            },
        )
        .await?;
    zephyr::printkln!("rust trouble: advertising as Rust Trouble");
    TX_START.signal(());
    Ok(advertiser.accept().await?.with_attribute_server(server)?)
}

async fn gatt_events(
    connection: &GattConnection<'_, '_, DefaultPacketPool>,
    server: &'static Server<'static>,
) {
    loop {
        match connection.next().await {
            GattConnectionEvent::Disconnected { reason } => {
                zephyr::printkln!("rust trouble: disconnected: {:?}", reason);
                return;
            }
            GattConnectionEvent::Gatt { event } => {
                let reply = match event {
                    GattEvent::Read(event) => event.accept(),
                    GattEvent::Write(event) => {
                        if event.handle() == server.rust_service.message.handle {
                            event.with_data(|offset, data| {
                                zephyr::printkln!(
                                    "rust trouble: GATT write at {}: {:?}",
                                    offset,
                                    data
                                );
                            });
                        }
                        event.accept()
                    }
                    _ => event.accept(),
                };
                if let Ok(reply) = reply {
                    let _ = reply.send().await;
                }
            }
            _ => {}
        }
    }
}
