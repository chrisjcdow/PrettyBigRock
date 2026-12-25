# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Christopher Cameron-Dow
#
# The BIOS second stage, at 0x8000 in 16-bit real mode. It asks the BIOS for the memory map and
# the screen's modes, switches to 64-bit mode and calls the Rust third stage, `bios_main`. Rust does
# the rest, and calls the BIOS through `bios_call` below when it needs the disk.
#
# Low memory it uses (see also boot/bios/src/main.rs, which reads these):
#   0x0500 boot drive (byte)
#   0x0520 bios_call's registers: EAX, EBX, ECX, EDX, ESI, EDI, then the flags (28 bytes)
#   0x0540 bios_call's saved stack pointer (8 bytes)
#   0x0700 disk address packet        0x1000 E820 count (word), entries of 24 bytes from 0x1008
#   0x2000 VBE controller info        0x2200 VBE mode info          0x2400 VBE mode list copy
#   0x2600 chosen VBE mode (word, 0 = none)   0x2604 best area so far (dword)
#   0x3000-0x6FFF temporary page tables
#   below 0x7C00 the stack, in 16-bit mode
#   0x6D000-0x6EFFF page directories for the third and fourth GiB
#   0x70000-0x77FFF disk buffer, then the first stack in 64-bit mode, down from 0x80000

.section .stage2, "ax"
.code16
.global stage2_start
stage2_start:
    mov si, offset msg_hello
    call print

    # --- A20 line on: through the BIOS, and through the "fast A20" port.
    mov ax, 0x2401
    int 0x15
    in al, 0x92
    or al, 2
    and al, 0xFE
    out 0x92, al

    # --- The memory map (E820).
    xor ebx, ebx
    mov di, 0x1008
    xor bp, bp
e820_next:
    mov eax, 0xE820
    mov edx, 0x534D4150         # "SMAP"
    mov ecx, 24
    mov dword ptr [di + 20], 1  # "valid" in case the BIOS doesn't write the extended field
    int 0x15
    jc e820_done
    cmp eax, 0x534D4150
    jne e820_done
    test ecx, ecx
    jz e820_skip
    inc bp
    add di, 24
    cmp bp, 120
    jae e820_done
e820_skip:
    test ebx, ebx
    jnz e820_next
e820_done:
    mov word ptr [0x1000], bp

    # --- Graphics: the largest 32-bit linear-framebuffer mode up to 1920x1080.
    mov word ptr [0x2600], 0
    mov dword ptr [0x2604], 0
    mov di, 0x2000
    mov dword ptr [di], 0x32454256  # "VBE2"
    mov ax, 0x4F00
    int 0x10
    cmp ax, 0x004F
    jne vbe_done
    push ds                     # copy the mode list: it may live in a buffer we reuse
    lds si, [0x200E]
    mov di, 0x2400
    mov cx, 255
copy_modes:
    lodsw
    cmp ax, 0xFFFF
    je copy_end
    stosw
    loop copy_modes
copy_end:
    pop ds
    mov word ptr es:[di], 0xFFFF
    mov si, 0x2400
scan:
    lodsw
    cmp ax, 0xFFFF
    je scan_done
    mov cx, ax
    push si
    push cx
    mov ax, 0x4F01
    mov di, 0x2200
    int 0x10
    pop cx
    pop si
    cmp ax, 0x004F
    jne scan
    mov ax, word ptr [0x2200]   # attributes: supported, colour, graphics, linear framebuffer
    and ax, 0x99
    cmp ax, 0x99
    jne scan
    cmp byte ptr [0x2219], 32   # bits per pixel
    jne scan
    cmp byte ptr [0x221B], 6    # direct colour
    jne scan
    movzx eax, word ptr [0x2212]
    cmp eax, 1920
    ja scan
    movzx ebx, word ptr [0x2214]
    cmp ebx, 1080
    ja scan
    imul eax, ebx
    cmp eax, dword ptr [0x2604]
    jbe scan
    mov dword ptr [0x2604], eax
    mov word ptr [0x2600], cx
    jmp scan
scan_done:
    mov cx, word ptr [0x2600]
    test cx, cx
    jz vbe_done
    mov ax, 0x4F01              # fetch the chosen mode's details again
    mov di, 0x2200
    int 0x10
    # (Rust sets it, once it has a system to start: until then the BIOS can show messages.)
vbe_done:

    # --- 64-bit mode, with the first 4 GiB identity-mapped by 2 MiB pages: "identity" means
    # each virtual address is the same physical address. All 4 GiB, not just where the loader
    # lives, because a real PC keeps its ACPI tables just below its memory hole, near 3 GiB,
    # and the third stage reads them (Roxy reset when only 2 GiB were mapped: a read there
    # faulted, and with no handlers yet, a fault restarts the processor).
    cli
    xor eax, eax
    mov di, 0x3000
    mov cx, 0x1000
    rep stosd
    mov dword ptr [0x3000], 0x4003
    mov dword ptr [0x4000], 0x5003
    mov dword ptr [0x4008], 0x6003
    mov dword ptr [0x4010], 0x6D003
    mov dword ptr [0x4018], 0x6E003
    mov di, 0x5000
    mov eax, 0x83
    mov cx, 1024
1:
    mov dword ptr [di], eax
    add eax, 0x200000
    add di, 8
    loop 1b
    # The third and fourth GiB's directories are above 64 KiB, so they're reached through ES.
    # Each entry's high half is written too: that memory wasn't cleared.
    push es
    mov dx, 0x6D00
    mov es, dx
    xor di, di
    mov cx, 1024
1:
    mov dword ptr es:[di], eax
    mov dword ptr es:[di + 4], 0
    add eax, 0x200000
    add di, 8
    loop 1b
    pop es
    lgdt [gdt_pointer]
    mov eax, cr4
    or eax, 0x20                # PAE
    mov cr4, eax
    mov eax, 0x3000
    mov cr3, eax
    mov ecx, 0xC0000080
    rdmsr
    or eax, 0x100               # long mode
    wrmsr
    mov eax, cr0
    or eax, 0x80000001          # paging and protection on together
    mov cr0, eax
    .byte 0x66, 0xEA            # jmp 0x08:long_mode
    .long long_mode
    .word 0x08

# print: the zero-terminated text at SI, through the BIOS.
print:
    pushad
1:
    lodsb
    test al, al
    jz 2f
    mov ah, 0x0E
    mov bx, 7
    int 0x10
    jmp 1b
2:
    popad
    ret

.balign 8
gdt:
    .quad 0
    .quad 0x00AF9A000000FFFF    # 0x08: 64-bit code
    .quad 0x00CF92000000FFFF    # 0x10: data
    .quad 0x00CF9A000000FFFF    # 0x18: 32-bit code, on the way back to 16-bit mode
    .quad 0x00009A000000FFFF    # 0x20: 16-bit code
    .quad 0x000092000000FFFF    # 0x28: 16-bit data
gdt_pointer:
    .word 47
    .long gdt
real_idt_pointer:               # the BIOS's interrupt table, at address 0
    .word 0x3FF
    .long 0

msg_hello:   .asciz "PrettyBigRock BIOS loader\r\n"

.code64
long_mode:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax
    mov rsp, 0x80000
    call bios_main
1:
    hlt
    jmp 1b

# bios_call(number: u8): calls BIOS interrupt `number` with the registers at 0x520, and puts what
# they are afterwards back there. A BIOS is 16-bit code that knows nothing of paging or 64-bit
# mode, so this goes all the way back to how the processor starts, step by step (64-bit mode, 32-bit
# with paging, without, 16-bit protected, real), and then forward again. Everything here is
# below 64 KiB, where each of those modes can reach it at the same address.
.global bios_call
bios_call:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov byte ptr [bios_number], dil
    mov qword ptr [0x540], rsp
    cli
    push 0x18                   # a far return, to 32-bit code
    lea rax, [rip + leave_64]
    push rax
    .byte 0x48, 0xCB            # retfq
.code32
leave_64:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov eax, cr0
    and eax, 0x7FFFFFFF         # paging off, which ends 64-bit mode
    mov cr0, eax
    mov ecx, 0xC0000080
    rdmsr
    and eax, 0xFFFFFEFF
    wrmsr
    mov eax, cr4
    and eax, 0xFFFFFFDF
    mov cr4, eax
    .byte 0xEA                  # jmp 0x20:leave_32
    .long leave_32
    .word 0x20
.code16
leave_32:
    mov ax, 0x28                # segments as 16-bit mode has them: 64 KiB
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov eax, cr0
    and eax, 0xFFFFFFFE         # protection off
    mov cr0, eax
    .byte 0xEA                  # jmp 0x0000:real_mode
    .word real_mode, 0
real_mode:
    xor ax, ax
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    mov sp, 0x7C00
    lidt [real_idt_pointer]
    mov eax, dword ptr [0x520]
    mov ebx, dword ptr [0x524]
    mov ecx, dword ptr [0x528]
    mov edx, dword ptr [0x52C]
    mov esi, dword ptr [0x530]
    mov edi, dword ptr [0x534]
    sti
    .byte 0xCD                  # int, with the number written above
bios_number:
    .byte 0
    pushfd
    cli
    cld
    push ds
    push 0
    pop ds                      # (a BIOS may leave its own segments behind)
    mov dword ptr [0x520], eax
    mov dword ptr [0x524], ebx
    mov dword ptr [0x528], ecx
    mov dword ptr [0x52C], edx
    mov dword ptr [0x530], esi
    mov dword ptr [0x534], edi
    pop ax
    pop dword ptr [0x538]       # the flags
    lgdt [gdt_pointer]
    mov eax, cr4                # and forward again, as the second stage did
    or eax, 0x20
    mov cr4, eax
    mov eax, 0x3000
    mov cr3, eax
    mov ecx, 0xC0000080
    rdmsr
    or eax, 0x100
    wrmsr
    mov eax, cr0
    or eax, 0x80000001
    mov cr0, eax
    .byte 0x66, 0xEA            # jmp 0x08:back_in_64
    .long back_in_64
    .word 0x08
.code64
back_in_64:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax
    mov rsp, qword ptr [0x540]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret
