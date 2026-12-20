// The program has no assets. Each generated shortcut adds its own icon,
// NACP and bounded launch record without duplicating the streaming client.
.section .rodata.aria_relay,"a",%progbits
.balign 8
.global aria_relay_size
aria_relay_size:
.quad .Lend - aria_relay_program
.global aria_relay_program
aria_relay_program:
.incbin "build/relay.nro"
.Lend:
