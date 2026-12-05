//! The CPU's ports: the control pair, the address, the read-ahead byte and the registers.

mod common;

use common::*;
use forge_tms9918::Video;

#[test]
fn reads_come_from_the_read_ahead_byte_and_count_the_address_up() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.write(0x0100, &[1, 2, 3]);
    assert_eq!(rig.read(0x0100, 3), vec![1, 2, 3]);
    // The read ahead at the address setup counted it up once more.
    assert_eq!(rig.vdp.address(), 0x0104);
}

#[test]
fn a_written_byte_is_also_the_next_one_read() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.write(0x0200, &[9, 8]);
    rig.write(0x0100, &[0x55]);
    let b = rig.vdp.read_data(rig.t);
    assert_eq!(b, 0x55);
}

#[test]
fn the_address_wraps_from_3fff_to_0() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.write(0x3FFF, &[7, 8]);
    rig.vdp.run_to(rig.t + 1000);
    assert_eq!(rig.vdp.vram()[0x3FFF], 7);
    assert_eq!(rig.vdp.vram()[0], 8);
}

#[test]
fn a_status_read_between_two_control_bytes_starts_the_pair_again() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.control(0x12);
    rig.status();
    rig.control(0x34);
    rig.control(0x87);
    assert_eq!(rig.vdp.registers()[7], 0x34);
}

#[test]
fn a_data_port_access_between_two_control_bytes_starts_the_pair_again() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.control(0x12);
    rig.vdp.read_data(rig.t);
    rig.t += STEP;
    rig.control(0x56);
    rig.control(0x87);
    assert_eq!(rig.vdp.registers()[7], 0x56);
}

#[test]
fn registers_keep_only_their_documented_bits() {
    let mut rig = Rig::new(Video::Ntsc);
    for r in 0..8 {
        rig.reg(r, 0xFF);
    }
    assert_eq!(rig.vdp.registers(), [0x03, 0xFB, 0x0F, 0xFF, 0x07, 0x7F, 0x07, 0xFF]);
}

#[test]
fn a_register_number_ignores_bits_6_to_3() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.control(0x21);
    rig.control(0xFA);
    assert_eq!(rig.vdp.registers()[2], 0x01);
}

#[test]
fn a_register_write_leaves_its_pair_in_the_address() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.reg(7, 0x34);
    assert_eq!(rig.vdp.address(), 0x0734);
}

#[test]
fn with_the_4k_bit_clear_addresses_reach_memory_in_another_order() {
    let mut rig = Rig::new(Video::Ntsc);
    rig.reg(1, 0x00);
    rig.write(0x1040, &[0xAB]);
    assert_eq!(rig.read(0x1040, 1), vec![0xAB]);
    // The write goes into memory when the drawing reaches it.
    rig.vdp.run_to(rig.t);
    // Address bit 12 is sent in the place of bit 6, and bits 6 to 11 one place up.
    assert_eq!(rig.vdp.vram()[0x00C0], 0xAB);
    rig.reg(1, 0x80);
    assert_eq!(rig.read(0x00C0, 1), vec![0xAB]);
}
