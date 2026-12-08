# forge-riot

Our own implementation of the MOS Technology 6532 RAM-I/O-Timer (RIOT):
128 bytes of static RAM, two 8-bit bidirectional I/O ports (`PORTA`, `PORTB`)
with direction registers (`DDRA`, `DDRB`), PA7 edge detection, and the
programmable interval timer (`TIM1T`, `TIM8T`, `TIM64T`, `T1024T`).

## What it rests on

Written from public documentation and from no emulator's source:

- MOS Technology, *MCS6532 RAM-I/O-Timer (RIOT)* data sheet (1976).
- Steve Wright, *Stella Programmer's Guide* (1979), for the Atari 2600's RIOT
  register mapping and timer intervals (facts only).
