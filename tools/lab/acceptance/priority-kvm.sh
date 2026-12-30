#!/usr/bin/env bash
# Probe KVM in the installed lab host. Exit 77 if the nested vCPU cannot run.
set -euo pipefail
address=$1
work=$2
path=/opt/cvl-acceptance/kvm-probe
cc -x c -O2 -Wall -Wextra -Werror -o "$work/kvm-probe" - <<'C'
#include <fcntl.h>
#include <linux/kvm.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

int main(void) {
    int kvm = open("/dev/kvm", O_RDWR | O_CLOEXEC);
    if (kvm < 0 || ioctl(kvm, KVM_GET_API_VERSION, 0) != KVM_API_VERSION)
        return 77;
    int vm = ioctl(kvm, KVM_CREATE_VM, 0);
    if (vm < 0) return 77;
    unsigned char *code = mmap(NULL, 4096, PROT_READ | PROT_WRITE,
                               MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (code == MAP_FAILED) return 77;
    code[0] = 0xf4; /* x86 HLT */
    struct kvm_userspace_memory_region memory = {
        .memory_size = 4096, .userspace_addr = (unsigned long)code,
    };
    if (ioctl(vm, KVM_SET_USER_MEMORY_REGION, &memory) < 0) return 77;
    int vcpu = ioctl(vm, KVM_CREATE_VCPU, 0);
    if (vcpu < 0) return 77;
    struct kvm_sregs segments;
    if (ioctl(vcpu, KVM_GET_SREGS, &segments) < 0) return 77;
    segments.cs.base = 0;
    segments.cs.selector = 0;
    struct kvm_regs registers = {.rflags = 2};
    if (ioctl(vcpu, KVM_SET_SREGS, &segments) < 0 ||
        ioctl(vcpu, KVM_SET_REGS, &registers) < 0) return 77;
    int bytes = ioctl(kvm, KVM_GET_VCPU_MMAP_SIZE, 0);
    if (bytes <= 0) return 77;
    struct kvm_run *run = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_SHARED, vcpu, 0);
    if (run == MAP_FAILED || ioctl(vcpu, KVM_RUN, 0) < 0) return 77;
    return run->exit_reason == KVM_EXIT_HLT ? 0 : 77;
}
C
"$CVL_SSH" "$address" sudo -n tee "$path" <"$work/kvm-probe" >/dev/null
"$CVL_SSH" "$address" sudo -n chmod 0755 "$path"
"$CVL_SSH" "$address" sudo -n sh -ec '
  if grep -qw vmx /proc/cpuinfo; then modprobe kvm_intel 2>/dev/null || true; fi
  if grep -qw svm /proc/cpuinfo; then modprobe kvm_amd 2>/dev/null || true; fi
  exec timeout 10 "$1"
' sh "$path" </dev/null
