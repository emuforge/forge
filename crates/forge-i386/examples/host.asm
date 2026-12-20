bits 32
; Runs instructions from standard input on the processor itself, for `host_compare`.
; A record is 16 code bytes, 8 registers, EFLAGS and 1,024 bytes of memory at 20000000h; the
; answer is the registers, EFLAGS and the memory afterwards.
global _start
section .bss
rec: resb 1076
out: resb 1060
savesp: resd 1
section .data
m1: dd 0x20000000,4096,7,0x32,-1,0
m2: dd 0x30000000,4096,7,0x32,-1,0
section .text
_start:
 mov eax,90
 mov ebx,m1
 int 0x80
 mov eax,90
 mov ebx,m2
 int 0x80
again:
 mov esi,rec
 mov edi,1076
rd: mov eax,3
 xor ebx,ebx
 mov ecx,esi
 mov edx,edi
 int 0x80
 test eax,eax
 jle done
 add esi,eax
 sub edi,eax
 jnz rd
 cld
 mov esi,rec
 mov edi,0x30000000
 mov ecx,4
 rep movsd
 ; trailing jmp
 mov byte [0x30000010],0xe9
 mov dword [0x30000011], after - 0x30000015
 mov esi,rec+52
 mov edi,0x20000000
 mov ecx,256
 rep movsd
 mov [savesp],esp
 mov esp,rec+48
 popfd
 mov esp,[rec+16+16]
 mov eax,[rec+16]
 mov ecx,[rec+20]
 mov edx,[rec+24]
 mov ebx,[rec+28]
 mov ebp,[rec+36]
 mov esi,[rec+40]
 mov edi,[rec+44]
 jmp 0x30000000
after:
 mov [out],eax
 mov [out+4],ecx
 mov [out+8],edx
 mov [out+12],ebx
 mov [out+16],esp
 mov [out+20],ebp
 mov [out+24],esi
 mov [out+28],edi
 mov esp,[savesp]
 pushfd
 pop dword [out+32]
 cld
 mov esi,0x20000000
 mov edi,out+36
 mov ecx,256
 rep movsd
 mov eax,4
 mov ebx,1
 mov ecx,out
 mov edx,1060
 int 0x80
 jmp again
done: mov eax,1
 xor ebx,ebx
 int 0x80
