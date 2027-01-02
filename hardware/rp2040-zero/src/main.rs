//! USB CDC test target with an onboard RGB heartbeat for the Waveshare RP2040-Zero.
#![no_std]
#![no_main]

use panic_halt as _;
use rp2040_hal::{
    Sio, Timer,
    clocks::{Clock, init_clocks_and_plls},
    entry,
    gpio::Pins,
    pac,
    pio::PIOExt,
    usb::UsbBus,
    watchdog::Watchdog,
};
use smart_leds::{RGB8, SmartLedsWrite};
use termshare_rp2040_zero::{Protocol, Reply};
use usb_device::{class_prelude::UsbBusAllocator, prelude::*};
use usbd_serial::{SerialPort, USB_CLASS_CDC};
use ws2812_pio::Ws2812Direct;

const WHITE: RGB8 = RGB8::new(32, 32, 32);
const OFF: RGB8 = RGB8::new(0, 0, 0);
const HALF_PERIOD_US: u32 = 500_000;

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
    let timer = Timer::new(p.TIMER, &mut p.RESETS, &clocks);
    let sio = Sio::new(p.SIO);
    let pins = Pins::new(p.IO_BANK0, p.PADS_BANK0, sio.gpio_bank0, &mut p.RESETS);
    let (mut pio, sm0, _, _, _) = p.PIO0.split(&mut p.RESETS);
    let mut led = Ws2812Direct::new(
        pins.gpio16.into_function(),
        &mut pio,
        sm0,
        clocks.system_clock.freq(),
    );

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
    let mut led_on = false;
    let mut last_toggle = timer.get_counter_low();
    loop {
        // Keep blinking before USB enumeration and while a reply is pending.
        let now = timer.get_counter_low();
        if now.wrapping_sub(last_toggle) >= HALF_PERIOD_US {
            last_toggle = now;
            led_on = !led_on;
            led.write([if led_on { WHITE } else { OFF }]).unwrap();
        }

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
