#include "planner.hpp"

#include "util.hpp"

#include <algorithm>
#include <bit>
#include <cstdlib>
#include <cctype>
#include <set>
#include <stdexcept>
#include <sys/un.h>
#include <unistd.h>

namespace hayate {

namespace {

std::string mac_from_name(const std::string& name) {
    uint64_t h = fnv1a64(name);
    return "52:54:00:" + hex_str((h >> 16) & 0xff, 2) + ":" + hex_str((h >> 8) & 0xff, 2) + ":" + hex_str(h & 0xff, 2);
}

bool parse_qemu_version(const std::string& version, int& major, int& minor) {
    // "QEMU emulator version 7.2.22 (Debian ...)" or "qemu-system-x86_64 version 8.2.2"
    size_t i = 0;
    while (i < version.size()) {
        if (std::isdigit(static_cast<unsigned char>(version[i]))) {
            size_t j = i;
            while (j < version.size() && std::isdigit(static_cast<unsigned char>(version[j]))) ++j;
            if (j < version.size() && version[j] == '.') {
                size_t k = j + 1;
                size_t m = k;
                while (m < version.size() && std::isdigit(static_cast<unsigned char>(version[m]))) ++m;
                if (m > k) {
                    major = std::atoi(version.substr(i, j - i).c_str());
                    minor = std::atoi(version.substr(k, m - k).c_str());
                    return true;
                }
            }
        }
        ++i;
    }
    return false;
}

bool parse_resolution(const std::string& res, int& xres, int& yres) {
    auto x = res.find('x');
    if (x == std::string::npos) x = res.find('X');
    if (x == std::string::npos || x == 0 || x + 1 >= res.size()) return false;
    int64_t w = 0, h = 0;
    if (!parse_i64(res.substr(0, x), w) || !parse_i64(res.substr(x + 1), h)) return false;
    if (w < 640 || w > 7680 || h < 480 || h > 4320) return false;
    xres = static_cast<int>(w);
    yres = static_cast<int>(h);
    return true;
}

// Minimal VRAM needed for a 32-bit framebuffer at WxH. The standard VGA
// device advertises RAM-sized modes to macOS, so over-allocating VRAM makes
// the guest pick a much larger resolution (128 MiB -> 5120x2880) instead of
// the requested one. Keep at least 8 MiB and round up to whole MiB.
int vgamem_for_resolution(int w, int h) {
    const int64_t bytes = static_cast<int64_t>(w) * static_cast<int64_t>(h) * 4;
    const int64_t mib = (bytes + (1024 * 1024 - 1)) / (1024 * 1024);
    return static_cast<int>(std::bit_ceil(static_cast<unsigned>(std::max<int64_t>(mib, 8))));
}

} // namespace

Plan build_plan(const Host& h, const PlanSpec& s) {
    const Storage storage = probe_storage(s.disk);
    const bool automatic = s.aio.empty() || s.aio == "auto";
    const bool check = s.aio == "io_uring" || (automatic && storage.solid_state());
    return build_plan(h, s, storage, check && qemu_uring_available(s.qemu_bin.empty() ? h.qemu_path : s.qemu_bin));
}

Plan build_plan(const Host& h, const PlanSpec& s, const Storage& storage, bool uring_available) {
    Plan p;
    p.name = s.name.empty() ? "macos" : s.name;
    p.profile = s.profile.empty() ? "kaze" : s.profile;
    p.created_at = iso_time_now();
    p.host_cores = static_cast<int>(h.cores.size());
    p.host_logical = h.logical_cpus;
    p.host_threads_per_core = h.threads_per_core;
    p.host_mem_total_mib = h.mem_total_kib / 1024;
    p.host_mem_available_mib = h.mem_available_kib / 1024;
    p.ssh_port = s.ssh_port;
    p.guest_ssh_port = s.guest_ssh_port;
    if (p.ssh_port < 1 || p.ssh_port > 65535 || p.guest_ssh_port < 1 || p.guest_ssh_port > 65535) {
        p.errors.push_back("host and guest SSH ports must be in 1..65535");
    }
    p.gpu = s.gpu;
    p.disk_bus = s.disk_bus;

    const bool is_kaze = p.profile == "kaze";
    const bool is_hayate = p.profile == "hayate";
    const bool is_shizuku = p.profile == "shizuku";
    if (!is_kaze && !is_hayate && !is_shizuku) {
        p.errors.push_back("unknown profile '" + p.profile + "' (expected kaze, hayate or shizuku)");
        p.profile = "kaze";
    }

    // ---- CPU planning ----
    const int phys = std::max(1, p.host_cores);
    int auto_vcpus = h.recommended_vcpus();
    if (is_hayate && h.threads_per_core < 2 && phys > 1) auto_vcpus = std::min(auto_vcpus, phys - 1);
    if (is_shizuku) auto_vcpus = std::min(2, auto_vcpus);

    int vcpus = s.cpus > 0 ? s.cpus : auto_vcpus;
    if (vcpus < 1) {
        p.errors.push_back("vCPU count must be >= 1");
        vcpus = 1;
    }
    if (vcpus > phys) {
        p.warnings.push_back(fmt("requested %d vCPUs but host has %d physical cores; clamping to %d (guest threads=1)", vcpus, phys, phys));
        vcpus = phys;
    }
    p.cpu_quota = h.cpu_quota;
    if (h.cpu_quota > 0 && vcpus > h.cpu_quota) {
        p.warnings.push_back(fmt("CPU quota limits this process to %d vCPU(s); reducing from %d", h.cpu_quota, vcpus));
        vcpus = h.cpu_quota;
    }
    p.vcpus = vcpus;

    // vCPU pinning: one guest vCPU per physical core, primary SMT thread first.
    p.vcpu_cpus.reserve(static_cast<size_t>(vcpus));
    for (int i = 0; i < vcpus && i < static_cast<int>(h.cores.size()); ++i) {
        const PhysicalCore& c = h.cores[static_cast<size_t>(i)];
        p.vcpu_cpus.push_back({c.primary()});
    }
    if (!is_shizuku && is_hayate) {
        // Housekeeping CPUs: prefer threads of completely unused physical cores first
        // so QEMU/VNC/iothread never contend with vCPU SMT siblings.
        std::set<int> emu_free_cores;
        std::set<int> emu_siblings;
        for (int i = 0; i < static_cast<int>(h.cores.size()); ++i) {
            const PhysicalCore& c = h.cores[static_cast<size_t>(i)];
            if (i < vcpus) {
                for (int t : c.threads) {
                    if (t != c.primary()) emu_siblings.insert(t);
                }
            } else {
                for (int t : c.threads) emu_free_cores.insert(t);
            }
        }
        p.emulator_cpus.assign(emu_free_cores.begin(), emu_free_cores.end());
        if (p.emulator_cpus.empty()) {
            p.emulator_cpus.assign(emu_siblings.begin(), emu_siblings.end());
        }
        if (!p.emulator_cpus.empty()) {
            p.iothread_cpus.push_back(p.emulator_cpus.front());
            p.affinity_mode = "full";
        } else {
            p.affinity_mode = "vcpu";
            p.warnings.push_back("no free SMT threads to reserve for the emulator; housekeeping threads are not pinned");
        }
    } else {
        p.affinity_mode = "vcpu";
    }

    // ---- Memory planning ----
    const uint64_t desired = s.memory_mib > 0 ? s.memory_mib / 256 * 256 : (is_shizuku ? 4096 : 8192);
    p.memory_auto = s.memory_mib == 0;
    const uint64_t available = p.memory_auto ? h.auto_available_mib() : std::min(h.mem_available_kib, h.mem_total_kib) / 1024;
    p.host_reserve_mib = p.memory_auto ? h.reserve_mib() : Host::min_reserve_mib;
    if (available < p.host_mem_available_mib) p.warnings.push_back("automatic memory limited by cgroup memory.high to avoid reclaim stalls");
    const uint64_t pool = h.hugepages_available_mib() / 256 * 256;
    const bool want_hp = s.hugepages == 1 || (s.hugepages == -1 && (!is_shizuku || (p.memory_auto && pool >= desired)));
    p.hugepages = want_hp && (pool >= desired || (pool >= 2048 && (s.memory_mib == 0 || pool * 4 >= desired * 3)));
    uint64_t capacity = 0;
    if (p.hugepages) {
        p.memory_backend_kind = "hugepages";
        p.host_reserve_mib = Host::min_reserve_mib;
        if (available >= p.host_reserve_mib) capacity = pool;
    } else {
        if (available > p.host_reserve_mib) capacity = (available - p.host_reserve_mib) / 256 * 256;
        if (s.hugepages == 1) p.warnings.push_back("not enough writable, unreserved 2 MiB hugepages; using regular RAM");
    }
    if (capacity < std::min<uint64_t>(1024, desired)) {
        p.errors.push_back("not enough available memory: " + std::to_string(available) + " MiB available, " +
                           std::to_string(p.host_reserve_mib) + " MiB reserved for Linux; close applications and try again");
    } else if (desired > capacity) {
        p.warnings.push_back("memory clamped from " + std::to_string(desired) + " MiB to " + std::to_string(capacity) +
                             (p.hugepages ? " MiB to fit the free hugepage pool" : " MiB to leave " + std::to_string(p.host_reserve_mib) + " MiB for Linux"));
    }
    p.memory_mib = static_cast<int>(std::min(desired, std::max<uint64_t>(1024, capacity)));
    if (h.memory_pressure >= 1) p.warnings.push_back("Linux is waiting for memory; close heavy applications before starting the VM");
    if (h.io_pressure >= 20) p.warnings.push_back("high host I/O pressure: wait for other disk activity to finish if the VM stalls");
    if (h.cpu_pressure >= 20) p.warnings.push_back("high CPU pressure: other processes are waiting for CPU time");

    // ---- Storage ----
    p.cache = s.cache;
    if (p.cache.empty() || p.cache == "auto") p.cache = "writeback";
    if (p.cache == "unsafe") p.warnings.push_back("cache=unsafe ignores guest flushes; a power loss can corrupt the VM disk. Prefer writeback");
    if (s.install && p.disk_bus == "nvme") p.warnings.push_back("If macOS installation stalls or returns to Recovery, retry with --disk-bus sata (AHCI)");
    if (p.cache != "none" && p.cache != "writeback" && p.cache != "unsafe") {
        p.warnings.push_back("unknown cache mode '" + p.cache + "'; using 'writeback'");
        p.cache = "writeback";
    }
    int qmaj = 0, qmin = 0;
    p.storage = storage;
    if (auto error = disk_error(s.disk, storage); !error.empty()) {
        p.errors.push_back(error);
    } else if (storage.total_bytes && storage.available_bytes < (4ULL << 30)) {
        p.warnings.push_back("less than 4 GiB free on the VM disk filesystem; a growing image may pause the guest");
    }
    if (storage.kind == "tmpfs") p.warnings.push_back("VM disk is on tmpfs: it uses host memory and will not survive a reboot");
    p.aio = s.aio;
    if (p.aio.empty() || p.aio == "auto") p.aio = storage.solid_state() && uring_available ? "io_uring" : "threads";
    if (p.aio != "io_uring" && p.aio != "threads") {
        p.warnings.push_back("unknown aio mode '" + p.aio + "'; using 'threads'");
        p.aio = "threads";
    }
    if (p.aio == "io_uring" && !uring_available) {
        p.warnings.push_back("could not verify io_uring with this QEMU in the current environment; using aio=threads");
        p.aio = "threads";
    }
    p.io_uring = p.aio == "io_uring";
    if (storage.kind == "hdd" && (p.cache == "none" || p.io_uring)) {
        p.warnings.push_back("VM disk is on a rotational HDD (" + storage.device + "); try cache=writeback and aio=threads if I/O stalls");
    }
    if (p.disk_bus != "sata" && p.disk_bus != "nvme" && p.disk_bus != "virtio") {
        p.errors.push_back("unsupported disk bus '" + p.disk_bus + "' (expected sata, nvme or virtio)");
        p.disk_bus = "sata";
    }

    // ---- Audio & Voice Input ----
    p.audio = s.audio == 1 || (s.audio == -1 && h.has_audio);
    if (s.audio == 1 && !h.has_audio) p.warnings.push_back("audio forced on but no host audio device was detected; QEMU may fail to open the audio backend");
    if (!p.audio && s.audio == -1) p.warnings.push_back("no host audio device detected; audio disabled");
    p.audio_device = s.audio_device.empty() ? "usb-audio" : s.audio_device;
    if (p.audio_device != "usb-audio" && p.audio_device != "hda" && p.audio_device != "both") {
        p.warnings.push_back("unknown audio_device '" + p.audio_device + "'; using 'usb-audio'");
        p.audio_device = "usb-audio";
    }
    if (p.audio) {
        std::string ab = s.audio_backend.empty() ? "auto" : s.audio_backend;
        if (ab == "auto") {
            if (h.audio_hint == "pipewire") ab = "pipewire";
            else if (h.audio_hint == "pulse") ab = "pa";
            else if (h.has_audio) ab = "alsa";
            else ab = "none";
        }
        if (ab != "pipewire" && ab != "pa" && ab != "alsa" && ab != "none") {
            p.warnings.push_back("unknown audio_backend '" + ab + "'; using 'none'");
            ab = "none";
        }
        p.audio_backend = ab;
    } else {
        p.audio_backend = "none";
    }

    // ---- Display, Keyboard & Mouse ----
    p.display = s.display.empty() ? "vnc" : s.display;
    if (p.display != "vnc" && p.display != "gtk" && p.display != "sdl") {
        p.warnings.push_back("unknown display backend '" + p.display + "'; using 'vnc'");
        p.display = "vnc";
    }
    p.keymap = s.keymap;
    p.mouse = s.mouse.empty() ? "tablet" : s.mouse;
    if (p.mouse != "tablet" && p.mouse != "mouse" && p.mouse != "both") {
        p.warnings.push_back("unknown mouse mode '" + p.mouse + "'; using 'tablet'");
        p.mouse = "tablet";
    }
    if (p.mouse == "both") {
        p.warnings.push_back("mouse='both' registers a relative usb-mouse next to the usb-tablet; QEMU makes the relative device current and the cursor can drift. Prefer mouse='tablet' (absolute pointer with scroll wheel)");
    }
    int xres = 1920, yres = 1080;
    if (!s.resolution.empty()) {
        if (!parse_resolution(s.resolution, xres, yres)) {
            p.warnings.push_back("invalid resolution '" + s.resolution + "' (expected WxH, e.g. 1920x1080); using 1920x1080");
            xres = 1920;
            yres = 1080;
        }
    }
    p.resolution = fmt("%dx%d", xres, yres);

    // ---- Required paths ----
    for (const auto* path : {&s.vm_dir, &s.disk, &s.opencore, &s.ovmf_code, &s.ovmf_vars, &s.base_system}) {
        if (path->find(',') != std::string::npos) {
            p.errors.push_back("QEMU device paths cannot contain commas: " + *path);
        }
    }
    if (s.vm_dir.empty()) p.errors.push_back("vm_dir is required");
    if (s.opencore.empty()) p.errors.push_back("opencore image path is required (see 'hayate setup')");
    else if (!path_exists(s.opencore)) p.errors.push_back("OpenCore image not found: " + s.opencore);
    if (s.ovmf_code.empty()) p.errors.push_back("OVMF code path is required (see 'hayate setup')");
    else if (!path_exists(s.ovmf_code)) p.errors.push_back("OVMF code file not found: " + s.ovmf_code);
    if (s.ovmf_vars.empty()) p.errors.push_back("OVMF vars path is required (see 'hayate setup')");
    else if (!path_exists(s.ovmf_vars)) p.errors.push_back("OVMF vars file not found: " + s.ovmf_vars);
    if (s.install && s.base_system.empty()) p.errors.push_back("install mode requires base_system (BaseSystem.img)");
    else if (!s.base_system.empty() && !path_exists(s.base_system)) p.errors.push_back("BaseSystem image not found: " + s.base_system);

    // ---- Environment checks ----
    std::string qemu_bin = s.qemu_bin;
    if (qemu_bin.empty()) qemu_bin = h.qemu_path.empty() ? "qemu-system-x86_64" : h.qemu_path;
    std::string resolved_qemu;
    if (!find_in_path(qemu_bin, resolved_qemu)) {
        p.warnings.push_back("QEMU binary not found: " + qemu_bin + " (install qemu-system-x86 or set qemu.bin)");
    }
    p.qemu_bin = qemu_bin;

    if (!h.kvm_device) p.warnings.push_back("KVM is not accessible (/dev/kvm missing or not writable); QEMU cannot start with -accel kvm");
    if (h.kvm_loaded && h.has_svm && h.kvm_ignore_msrs != "Y") {
        p.warnings.push_back("AMD host with KVM ignore_msrs=" + (h.kvm_ignore_msrs.empty() ? std::string("?") : h.kvm_ignore_msrs) +
                             ": macOS guests need ignore_msrs=1 (run 'hayate tune' or 'sudo sysctl -w ...')");
    }
    if (h.kvm_loaded && h.kvm_ignore_msrs.empty() && !h.has_svm && !h.has_vmx) {
        // no warning, unknown host
    }
    if (!h.qemu_version.empty() && parse_qemu_version(h.qemu_version, qmaj, qmin)) {
        if (qmaj < 8 || (qmaj == 8 && qmin < 2)) {
            p.warnings.push_back("QEMU " + std::to_string(qmaj) + "." + std::to_string(qmin) +
                                 " detected; QEMU >= 8.2.2 is recommended for modern macOS (Ventura+ needs AVX2 on the host)");
        }
    }
    if (!h.has_avx2 || !h.has_avx || !h.has_xsave) p.warnings.push_back("AVX2 is unavailable; modern macOS guests may not boot");
    if (p.gpu != "none") p.warnings.push_back("virtual display uses software rendering; the Linux GPU is not passed through to macOS");

    // ---- QEMU argv ----
    std::vector<std::string>& a = p.argv;
    a.reserve(76);
    a.push_back(p.qemu_bin);
    a.push_back("-name"); a.push_back("hayate-" + p.name);
    a.push_back("-machine");
    a.push_back(is_shizuku ? "q35,memory-backend=ram,max-ram-below-4g=1G,mem-merge=on"
                           : "q35,memory-backend=ram,max-ram-below-4g=1G");
    a.push_back("-accel"); a.push_back("kvm");
    if (s.cpu_model == "host") {
        p.cpu_arg = "host";
        p.warnings.push_back("cpu_model=host is experimental for macOS; the proven default is cpu_model=macos (Skylake-Client with GenuineIntel vendor)");
    } else if (s.cpu_model == "macos" || s.cpu_model.empty()) {
        std::string cpu_flags = "Skylake-Client,-hle,-rtm,kvm=on,vendor=GenuineIntel";
        if (!h.has_pcid) cpu_flags += ",-pcid";
        if (h.has_nonstop_tsc) cpu_flags += ",+invtsc";
        cpu_flags += ",vmware-cpuid-freq=on";
        const auto feature = [&](const char* name, bool available) {
            cpu_flags += available ? ",+" : ",-";
            cpu_flags += name;
        };
        feature("ssse3", h.has_ssse3);
        feature("sse4.2", h.has_sse4_2);
        feature("popcnt", h.has_popcnt);
        feature("aes", h.has_aes);
        feature("xsave", h.has_xsave);
        feature("xsaveopt", h.has_xsaveopt && h.has_xsave);
        const bool avx = h.has_avx && h.has_xsave;
        feature("avx", avx);
        feature("avx2", h.has_avx2 && avx);
        feature("fma", h.has_fma && avx);
        feature("bmi1", h.has_bmi1);
        feature("bmi2", h.has_bmi2);
        feature("f16c", h.has_f16c && avx);
        feature("movbe", h.has_movbe);
        cpu_flags += ",check";
        p.cpu_arg = std::move(cpu_flags);
    } else {
        p.cpu_arg = s.cpu_model;
        p.warnings.push_back("using custom cpu model: " + s.cpu_model);
    }
    a.push_back("-cpu"); a.push_back(p.cpu_arg);
    a.push_back("-smp"); a.push_back(fmt("%d,sockets=1,cores=%d,threads=1", p.vcpus, p.vcpus));
    if (p.hugepages) {
        a.push_back("-object");
        a.push_back(fmt("memory-backend-file,id=ram,size=%dM,mem-path=/dev/hugepages,share=on,prealloc=on,prealloc-threads=%d",
                        p.memory_mib, std::clamp(p.vcpus, 1, 2)));
    } else {
        a.push_back("-object");
        a.push_back(fmt("memory-backend-ram,id=ram,size=%dM,share=on", p.memory_mib));
    }
    a.push_back("-m"); a.push_back(std::to_string(p.memory_mib) + "M");
    a.push_back("-boot"); a.push_back("menu=off,strict=on");
    a.push_back("-global"); a.push_back("ICH9-LPC.acpi-pci-hotplug-with-bridge-support=off");
    a.push_back("-global"); a.push_back("ICH9-LPC.disable_s3=1");
    a.push_back("-global"); a.push_back("kvm-pit.lost_tick_policy=discard");
    a.push_back("-device"); a.push_back("isa-applesmc,osk=${WSM_OSK}");
    a.push_back("-smbios"); a.push_back("type=2");
    a.push_back("-drive"); a.push_back("if=pflash,format=raw,readonly=on,file=" + s.ovmf_code);
    a.push_back("-drive"); a.push_back("if=pflash,format=raw,file=" + s.ovmf_vars);
    a.push_back("-device"); a.push_back("ich9-ahci,id=sata");
    a.push_back("-drive");
    a.push_back("id=OpenCoreBoot,if=none,snapshot=on,format=qcow2,file=" + s.opencore);
    a.push_back("-device"); a.push_back("ide-hd,bus=sata.2,drive=OpenCoreBoot,bootindex=1");
    if (!s.base_system.empty()) {
        a.push_back("-drive");
        a.push_back("id=BaseSystem,if=none,snapshot=on,format=raw,file=" + s.base_system);
        a.push_back("-device"); a.push_back("ide-hd,bus=sata.3,drive=BaseSystem");
    }
    const char* l2_cache = is_hayate ? "32M" : (is_shizuku ? "8M" : "16M");
    const std::string hdd_drive = fmt("id=MacHDD,if=none,file=%s,format=qcow2,cache=%s,aio=%s,discard=unmap,detect-zeroes=unmap,l2-cache-size=%s,cache-clean-interval=900",
                                      s.disk.c_str(), p.cache.c_str(), p.aio.c_str(), l2_cache);
    if (p.disk_bus == "virtio") {
        a.push_back("-object"); a.push_back(is_shizuku ? "iothread,id=io1,poll-max-ns=0" : "iothread,id=io1");
        a.push_back("-drive"); a.push_back(hdd_drive);
        a.push_back("-device"); a.push_back(fmt("virtio-blk-pci,drive=MacHDD,iothread=io1,num-queues=%d", std::max(1, p.vcpus)));
    } else if (p.disk_bus == "nvme") {
        a.push_back("-drive"); a.push_back(hdd_drive);
        const int ioq = std::clamp(p.vcpus, 1, 64);
        a.push_back("-device"); a.push_back(fmt("nvme,drive=MacHDD,serial=HAYATE0001,max_ioqpairs=%d", ioq));
    } else {
        a.push_back("-drive"); a.push_back(hdd_drive);
        a.push_back("-device");
        a.push_back(storage.solid_state() ? "ide-hd,bus=sata.4,drive=MacHDD,rotation_rate=1" : "ide-hd,bus=sata.4,drive=MacHDD");
    }
    if (p.gpu == "vmware-svga") {
        a.push_back("-vga"); a.push_back("none");
        a.push_back("-device");
        a.push_back(is_shizuku ? "vmware-svga,vgamem_mb=64" : "vmware-svga,vgamem_mb=128");
        if (!p.resolution.empty()) {
            p.warnings.push_back("vmware-svga does not accept xres/yres/edid flags in QEMU; for guaranteed " + p.resolution + " at UEFI/macOS boot use --gpu std");
        }
    } else if (p.gpu == "std") {
        a.push_back("-vga"); a.push_back("none");
        a.push_back("-device");
        a.push_back(fmt("VGA,vgamem_mb=%d,xres=%d,yres=%d,xmax=%d,ymax=%d,edid=on,refresh_rate=60",
                        vgamem_for_resolution(xres, yres), xres, yres, xres, yres));
    } else if (p.gpu == "none") {
        a.push_back("-vga"); a.push_back("none");
    } else {
        p.errors.push_back("unsupported gpu '" + p.gpu + "' (expected vmware-svga, std or none)");
    }
    if (p.display == "gtk") {
        a.push_back("-display"); a.push_back("gtk,gl=off,grab-on-hover=off");
    } else if (p.display == "sdl") {
        a.push_back("-display"); a.push_back("sdl,gl=off");
    } else {
        a.push_back("-display"); a.push_back("none");
        p.vnc = s.vnc;
        if (!p.vnc.empty()) {
            a.push_back("-vnc"); a.push_back(p.vnc);
        } else {
            p.warnings.push_back("VNC disabled; there is no graphical console");
        }
    }
    if (!p.keymap.empty()) {
        a.push_back("-k"); a.push_back(p.keymap);
    }
    a.push_back("-device"); a.push_back("qemu-xhci,id=xhci,p2=8,p3=8");
    a.push_back("-device"); a.push_back("usb-kbd,bus=xhci.0");
    if (p.mouse == "tablet" || p.mouse == "both") {
        a.push_back("-device"); a.push_back("usb-tablet,bus=xhci.0");
    }
    if (p.mouse == "mouse" || p.mouse == "both") {
        a.push_back("-device"); a.push_back("usb-mouse,bus=xhci.0");
    }
    if (p.audio) {
        if (p.audio_backend == "pipewire" || p.audio_backend == "pa") {
            a.push_back("-audiodev");
            a.push_back(fmt("%s,id=audio0,out.frequency=48000,in.frequency=48000", p.audio_backend.c_str()));
        } else {
            a.push_back("-audiodev");
            a.push_back(p.audio_backend + ",id=audio0");
        }
        if (p.audio_device == "usb-audio" || p.audio_device == "both") {
            a.push_back("-device");
            a.push_back("usb-audio,bus=xhci.0,audiodev=audio0,multi=on");
        }
        if (p.audio_device == "hda" || p.audio_device == "both") {
            a.push_back("-device"); a.push_back("ich9-intel-hda");
            a.push_back("-device"); a.push_back("hda-duplex,audiodev=audio0");
        }
    }
    a.push_back("-netdev");
    a.push_back(fmt("user,id=net0,hostfwd=tcp:127.0.0.1:%d-:%d", p.ssh_port, p.guest_ssh_port));
    a.push_back("-device");
    a.push_back("virtio-net-pci,netdev=net0,id=net0,mac=" + mac_from_name(p.name));
    a.push_back("-serial"); a.push_back("file:" + s.vm_dir + "/serial.log");
    a.push_back("-monitor"); a.push_back("none");
    p.qmp_socket = s.vm_dir + "/qmp.sock";
    if (p.qmp_socket.size() >= sizeof(sockaddr_un::sun_path)) {
        p.errors.push_back("QMP socket path too long; use a shorter data directory or VM name");
    }
    a.push_back("-qmp"); a.push_back("unix:" + p.qmp_socket + ",server=on,wait=off");
    for (auto& extra : s.extra_args) a.push_back(extra);

    return p;
}

std::string plan_to_json(const Plan& p) {
    JsonWriter w;
    w.reserve(4096);
    w.begin_object();
    w.kv("version", 1);
    w.kv("name", p.name);
    w.kv("profile", p.profile);
    w.kv("qemu_bin", p.qemu_bin);
    w.kv("vcpus", p.vcpus);
    w.kv("memory_mib", p.memory_mib).kv("memory_auto", p.memory_auto);
    w.kv("cpu_arg", p.cpu_arg);
    w.key("memory_backend").begin_object();
    w.kv("kind", p.memory_backend_kind).kv("hugepages", p.hugepages).end_object();
    w.kv("cache", p.cache).kv("aio", p.aio).kv("io_uring", p.io_uring);
    w.key("storage");
    p.storage.write_json(w);
    w.kv("disk_bus", p.disk_bus).kv("gpu", p.gpu).kv("resolution", p.resolution).kv("display", p.display).kv("vnc", p.vnc);
    w.kv("keymap", p.keymap).kv("mouse", p.mouse);
    w.kv("audio", p.audio).kv("audio_backend", p.audio_backend).kv("audio_device", p.audio_device);
    w.kv("ssh_port", p.ssh_port).kv("guest_ssh_port", p.guest_ssh_port).kv("qmp", p.qmp_socket);
    w.kv("hostfwd_bind", p.ssh_hostfwd_bind);
    w.key("affinity").begin_object();
    w.kv("mode", p.affinity_mode);
    w.key("vcpu").begin_array();
    for (auto& cpus : p.vcpu_cpus) {
        w.begin_array();
        for (int c : cpus) w.number(c);
        w.end_array();
    }
    w.end_array();
    w.key("emulator").begin_array();
    for (int c : p.emulator_cpus) w.number(c);
    w.end_array();
    w.key("iothread").begin_array();
    for (int c : p.iothread_cpus) w.number(c);
    w.end_array();
    w.end_object();
    w.key("host").begin_object();
    w.kv("cores", p.host_cores).kv("logical", p.host_logical).kv("threads_per_core", p.host_threads_per_core);
    w.kv("memory_total_mib", p.host_mem_total_mib).kv("memory_available_mib", p.host_mem_available_mib);
    w.kv("memory_reserve_mib", p.host_reserve_mib).kv("quota_cpus", p.cpu_quota);
    w.end_object();
    w.key("warnings").begin_array();
    for (auto& s : p.warnings) w.string(s);
    w.end_array();
    w.key("errors").begin_array();
    for (auto& s : p.errors) w.string(s);
    w.end_array();
    w.key("argv").begin_array();
    for (auto& s : p.argv) w.string(s);
    w.end_array();
    w.kv("created_at", p.created_at);
    w.end_object();
    return w.take();
}

PlanSpec spec_from_args(const Args& a) {
    PlanSpec s;
    s.name = a.get("name", "macos");
    s.profile = a.get("profile", "kaze");
    int64_t v = 0;
    if (!parse_i64(a.get("cpus", "0"), v) || v < 0 || v > 128) throw std::invalid_argument("cpus must be 0 (auto) or 1..128");
    s.cpus = static_cast<int>(v);
    if (!parse_i64(a.get("memory", "0"), v) || (v != 0 && (v < 256 || v > 1048576))) {
        throw std::invalid_argument("memory must be 0 (auto) or 256..1048576 MiB");
    }
    s.memory_mib = static_cast<int>(v);
    s.install = a.flag("install");
    s.vm_dir = a.get("vm-dir");
    s.disk = a.get("disk");
    s.opencore = a.get("opencore");
    s.ovmf_code = a.get("ovmf-code");
    s.ovmf_vars = a.get("ovmf-vars");
    s.base_system = a.get("base-system");
    s.qemu_bin = a.get("qemu-bin");
    s.gpu = a.get("gpu", "vmware-svga");
    s.resolution = a.get("resolution", "1920x1080");
    s.vnc = a.has("vnc") ? a.get("vnc") : "127.0.0.1:0";
    auto port = [](const std::string& value) {
        int64_t parsed = 0;
        return parse_i64(value, parsed) && parsed > 0 && parsed <= 65535 ? static_cast<int>(parsed) : 0;
    };
    s.ssh_port = port(a.get("ssh-port", "2222"));
    s.guest_ssh_port = port(a.get("guest-ssh-port", "22"));
    if (a.has("audio-on")) s.audio = 1;
    else if (a.has("audio-off")) s.audio = 0;
    s.audio_backend = a.get("audio-backend", "auto");
    s.audio_device = a.get("audio-device", "usb-audio");
    s.display = a.get("display", "vnc");
    s.keymap = a.get("keymap");
    s.mouse = a.get("mouse", "tablet");
    if (a.has("no-hugepages")) s.hugepages = 0;
    else if (a.has("hugepages")) s.hugepages = 1;
    s.cache = a.get("cache", "auto");
    s.aio = a.get("aio", "auto");
    s.disk_bus = a.get("disk-bus", "sata");
    s.cpu_model = a.get("cpu-model", "macos");
    s.extra_args = a.all("extra-arg");
    return s;
}

} // namespace hayate
