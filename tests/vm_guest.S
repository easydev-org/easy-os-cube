/* Minimal 64-bit guest kernel blob loaded at GPA 0x100000.
 * Entry: 64-bit long mode, identity-mapped low 1 GiB by the VMM's guest page
 * tables. Writes "VM_GUEST_OK\n" to COM1 (0x3f8) via PIO, then triggers a CPUID
 * exit and halts. */
.code64
.globl _start
_start:
    cld                      /* first byte 0xFC: vmm_rs treats it as a staged image */
    mov $0x3f8, %dx
    lea msg(%rip), %rsi
1:  lodsb
    test %al, %al
    jz 2f
    out %al, %dx
    jmp 1b
2:  mov $1, %eax
    xor %ecx, %ecx
    cpuid
    /* Touch a GPA outside the VMM's EPT window: EPT violation -> VMM stops. */
    mov $0x30000000, %rax
    mov (%rax), %rax
    hlt
    jmp 2b
msg:
    .asciz "VM_GUEST_OK\n"
