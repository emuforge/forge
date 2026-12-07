//! Unit tests for `forge-arm7tdmi`: ARM/Thumb instructions, banking, exceptions, and savestates.

use forge_arm7tdmi::{ARM_LR, ARM_PC, ARM_SP, Arm7Tdmi, ArmBus, ExecutionMode, PrivilegeMode};
use forge_state::{StateIo, Stateful};

struct FlatBus {
    mem: Vec<u8>,
    swi_count: u32,
}

impl FlatBus {
    fn new(size: usize) -> Self {
        Self { mem: vec![0; size], swi_count: 0 }
    }

    fn write_u32(&mut self, addr: u32, val: u32) {
        let a = addr as usize;
        self.mem[a..a + 4].copy_from_slice(&val.to_le_bytes());
    }

    fn write_u16(&mut self, addr: u32, val: u16) {
        let a = addr as usize;
        self.mem[a..a + 2].copy_from_slice(&val.to_le_bytes());
    }
}

impl ArmBus for FlatBus {
    fn load32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        let aligned = (address & !3) as usize % self.mem.len();
        let val = u32::from_le_bytes([
            self.mem[aligned],
            self.mem[aligned + 1],
            self.mem[aligned + 2],
            self.mem[aligned + 3],
        ]);
        val.rotate_right((address & 3) * 8)
    }

    fn load16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        let aligned = (address & !1) as usize % self.mem.len();
        let val = u32::from(u16::from_le_bytes([self.mem[aligned], self.mem[aligned + 1]]));
        if (address & 1) != 0 { val.rotate_right(8) } else { val }
    }

    fn load8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
        u32::from(self.mem[address as usize % self.mem.len()])
    }

    fn store32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u32, _cycles: &mut i32) {
        let aligned = (address & !3) as usize % self.mem.len();
        self.mem[aligned..aligned + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn store16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u16, _cycles: &mut i32) {
        let aligned = (address & !1) as usize % self.mem.len();
        self.mem[aligned..aligned + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn store8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u8, _cycles: &mut i32) {
        let idx = address as usize % self.mem.len();
        self.mem[idx] = value;
    }

    fn fetch32(&self, offset: u32) -> u32 {
        let a = (offset as usize) % self.mem.len();
        u32::from_le_bytes([self.mem[a], self.mem[a + 1], self.mem[a + 2], self.mem[a + 3]])
    }

    fn fetch16(&self, offset: u32) -> u16 {
        let a = (offset as usize) % self.mem.len();
        u16::from_le_bytes([self.mem[a], self.mem[a + 1]])
    }

    fn set_active_region(&mut self, cpu: &mut Arm7Tdmi, _address: u32) {
        cpu.active_mask = (self.mem.len() as u32 - 1) & !1;
        if cpu.execution_mode == ExecutionMode::Arm {
            cpu.active_mask &= !2;
        }
    }

    fn process_events(&mut self, cpu: &mut Arm7Tdmi) {
        cpu.next_event = cpu.cycles + 1000;
    }

    fn swi16(&mut self, cpu: &mut Arm7Tdmi, _immediate: u8) {
        self.swi_count += 1;
        cpu.raise_swi(self);
    }

    fn swi32(&mut self, cpu: &mut Arm7Tdmi, _immediate: u32) {
        self.swi_count += 1;
        cpu.raise_swi(self);
    }
}

#[test]
fn arm_alu_and_thumb_switch_execute_correctly() {
    let mut bus = FlatBus::new(0x1000);
    // 0x00: MOV R0, #10           (E3A0000A)
    // 0x04: MOV R1, #20           (E3A01014)
    // 0x08: ADDS R2, R0, R1       (E0902001)
    // 0x0C: ADD R3, PC, #1        (E28F3001) -> 0x0C + 8 + 1 = 0x15 (Thumb at 0x14)
    // 0x10: BX R3                 (E12FFF13)
    // 0x14 (Thumb): ADD R2, R2, #5 (3205)
    // 0x16 (Thumb): LSL R4, R2, #1 (0054) -> 35 << 1 = 70
    bus.write_u32(0x00, 0xE3A0_000A);
    bus.write_u32(0x04, 0xE3A0_1014);
    bus.write_u32(0x08, 0xE090_2001);
    bus.write_u32(0x0C, 0xE28F_3001);
    bus.write_u32(0x10, 0xE12F_FF13);
    bus.write_u16(0x14, 0x3205);
    bus.write_u16(0x16, 0x0054);

    let mut cpu = Arm7Tdmi::new();
    cpu.reset(&mut bus);
    for _ in 0..7 {
        cpu.step(&mut bus);
    }

    assert_eq!(cpu.execution_mode, ExecutionMode::Thumb);
    assert_eq!(cpu.gprs[0], 10);
    assert_eq!(cpu.gprs[1], 20);
    assert_eq!(cpu.gprs[2], 35);
    assert_eq!(cpu.gprs[4], 70);
    assert!(!cpu.cpsr.z());
    assert!(!cpu.cpsr.n());
}

#[test]
fn privilege_mode_banking_and_irq_preserve_registers() {
    let mut bus = FlatBus::new(0x1000);
    // IRQ handler at 0x18: SUBS PC, LR, #4 (E25EF004)
    bus.write_u32(0x18, 0xE25E_F004);
    // Main loop at 0x00: NOP (E1A00000) x2
    bus.write_u32(0x00, 0xE1A0_0000);
    bus.write_u32(0x04, 0xE1A0_0000);

    let mut cpu = Arm7Tdmi::new();
    cpu.reset(&mut bus);
    cpu.gprs[ARM_SP] = 0x0300_7F00;
    cpu.gprs[ARM_LR] = 0x1234_5678;

    cpu.set_privilege_mode(PrivilegeMode::Irq);
    cpu.gprs[ARM_SP] = 0x0300_7FA0;
    cpu.set_privilege_mode(PrivilegeMode::System);
    assert_eq!(cpu.gprs[ARM_SP], 0x0300_7F00);

    cpu.step(&mut bus);
    let pc_before = cpu.pc_address();
    cpu.raise_irq(&mut bus);
    assert_eq!(cpu.privilege_mode, PrivilegeMode::Irq);
    assert_eq!(cpu.gprs[ARM_SP], 0x0300_7FA0);
    assert!(cpu.cpsr.irq_disable());

    cpu.step(&mut bus); // SUBS PC, LR, #4
    assert_eq!(cpu.privilege_mode, PrivilegeMode::System);
    assert_eq!(cpu.gprs[ARM_SP], 0x0300_7F00);
    assert_eq!(cpu.pc_address(), pc_before);
    assert!(!cpu.cpsr.irq_disable());
}

#[test]
fn savestate_roundtrip_matches_cpu_state() {
    let mut bus = FlatBus::new(0x1000);
    let mut cpu = Arm7Tdmi::new();
    cpu.reset(&mut bus);
    cpu.gprs[0] = 0xDEAD_BEEF;
    cpu.gprs[ARM_PC] = 0x20;
    cpu.cpsr.set_nzcv(0, true, false);

    let mut save = StateIo::save();
    cpu.state(&mut save);
    let bytes = save.into_bytes();

    let mut restored = Arm7Tdmi::new();
    let mut load = StateIo::load(bytes);
    restored.state(&mut load);
    assert!(load.failed().is_none());
    assert_eq!(restored.gprs, cpu.gprs);
    assert_eq!(restored.cpsr, cpu.cpsr);
    assert_eq!(restored.execution_mode, cpu.execution_mode);
    assert_eq!(restored.privilege_mode, cpu.privilege_mode);
}
