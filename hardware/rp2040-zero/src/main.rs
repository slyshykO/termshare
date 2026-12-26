//! USB CDC test target for a Waveshare RP2040-Zero. No GPIO or sensors.
#![no_std]
#![no_main]

use panic_halt as _;
use rp2040_hal::{clocks::init_clocks_and_plls, entry, pac, usb::UsbBus, watchdog::Watchdog};
use termshare_rp2040_zero::{Protocol, Reply};
use usb_device::{class_prelude::UsbBusAllocator, prelude::*};
use usbd_serial::{SerialPort, USB_CLASS_CDC};

// SAFETY: memory.x reserves the first 256 bytes of flash for this boot stage.
#[unsafe(link_section = ".boot2")]
#[used]
static BOOT2: [u8; 256] = rp2040_boot2::BOOT_LOADER_W25Q080;

#[entry]
fn main() -> ! {
    let mut p = pac::Peripherals::take().unwrap();
    let mut watchdog = Watchdog::new(p.WATCHDOG);
    let clocks = init_clocks_and_plls(
        12_000_000,
        p.XOSC,
        p.CLOCKS,
        p.PLL_SYS,
        p.PLL_USB,
        &mut p.RESETS,
        &mut watchdog,
    )
    .ok()
    .unwrap();
    let bus = UsbBusAllocator::new(UsbBus::new(
        p.USBCTRL_REGS,
        p.USBCTRL_DPRAM,
        clocks.usb_clock,
        true,
        &mut p.RESETS,
    ));
    let mut port = SerialPort::new(&bus);
    // Example identifiers from usbd-serial for this local test fixture.
    let mut usb = UsbDeviceBuilder::new(&bus, UsbVidPid(0x16c0, 0x27dd))
        .strings(&[StringDescriptors::default()
            .manufacturer("Termshare")
            .product("RP2040-Zero serial fixture")
            .serial_number("TS-RP2040-TEST")])
        .unwrap()
        .device_class(USB_CLASS_CDC)
        .build();

    let mut protocol = Protocol::default();
    let mut reply = Reply::new();
    let mut sent = 0;
    let mut byte = [0];
    loop {
        usb.poll(&mut [&mut port]);
        if usb.state() != UsbDeviceState::Configured {
            protocol.disconnect();
            reply.clear();
            sent = 0;
            continue;
        }
        // Keep polling USB while the host applies backpressure. Consume the
        // next byte only when the previous reply is accepted in full.
        if sent < reply.len() {
            if let Ok(n) = port.write(&reply.as_bytes()[sent..]) {
                sent += n;
            }
        } else if let Ok(1) = port.read(&mut byte) {
            reply.clear();
            sent = 0;
            protocol.feed(byte[0], &mut reply);
        }
    }
}
