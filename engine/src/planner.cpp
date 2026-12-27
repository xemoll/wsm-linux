#include "planner.hpp"

#include "util.hpp"

#include <algorithm>
#include <cstdlib>
#include <cctype>
#include <set>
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
    return static_cast<int>(std::clamp<int64_t>(mib, 8, 512));
}

} // namespace

Plan build_plan(const Host& h, const PlanSpec& s) {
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
    bool have_free_threads = false;
    if (is_hayate && h.threads_per_core >= 2) have_free_threads = true;
    int auto_vcpus = phys;
    if (is_hayate && !have_free_threads) auto_vcpus = std::max(1, phys - 1);
    if (is_shizuku) auto_vcpus = std::min(2, phys);

    int vcpus = s.cpus > 0 ? s.cpus : auto_vcpus;
    if (vcpus < 1) {
        p.errors.push_back("vCPU count must be >= 1");
        vcpus = 1;
    }
    if (vcpus > phys) {
        p.warnings.push_back(fmt("requested %d vCPUs but host has %d physical cores; clamping to %d (guest threads=1)", vcpus, phys, phys));
        vcpus = phys;
    }
    p.vcpus = vcpus;

    // vCPU pinning: one guest vCPU per physical core, primary SMT thread first.
    std::set<int> used_primary;
    for (int i = 0; i < vcpus && i < static_cast<int>(h.cores.size()); ++i) {
        const PhysicalCore& c = h.cores[static_cast<size_t>(i)];
        p.vcpu_cpus.push_back({c.primary()});
        used_primary.insert(c.primary());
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
    uint64_t desired_mem = s.memory_mib > 0 ? static_cast<uint64_t>(s.memory_mib) : (is_shizuku ? 4096ULL : 8192ULL);
    const uint64_t host_reserve_mib = 2048;
    const uint64_t avail_mib = h.mem_available_kib / 1024;
    const uint64_t total_mib = h.mem_total_kib / 1024;
    const uint64_t usable_mib = std::min(avail_mib, total_mib);
    uint64_t cap_mib = usable_mib > host_reserve_mib ? usable_mib - host_reserve_mib : 0;
    if (cap_mib >= 1024) cap_mib = (cap_mib / 256) * 256; // 256 MiB grain, also 2 MiB hugepage aligned
    if (cap_mib < 1024) {
        p.errors.push_back(fmt("not enough available memory: %llu MiB available, 2048 MiB is reserved for the host", static_cast<unsigned long long>(avail_mib)));
        cap_mib = 1024;
    }
    if (desired_mem > cap_mib) {
        p.warnings.push_back(fmt("memory clamped from %llu MiB to %llu MiB (available %llu MiB, host reserve %llu MiB)",
                                 static_cast<unsigned long long>(desired_mem), static_cast<unsigned long long>(cap_mib),
                                 static_cast<unsigned long long>(avail_mib), static_cast<unsigned long long>(host_reserve_mib)));
        desired_mem = cap_mib;
    }
    desired_mem = (desired_mem / 256) * 256;
    if (desired_mem < 512) desired_mem = 512;
    p.memory_mib = static_cast<int>(desired_mem);

    // ---- Hugepages ----
    bool want_hp = s.hugepages == 1 || (s.hugepages == -1 && !is_shizuku);
    p.hugepages = false;
    p.memory_backend_kind = "ram";
    if (want_hp) {
        const uint64_t hp_page_mib = h.hugepage_size_kib / 1024;
        const uint64_t hp_free_mib = hp_page_mib ? ((h.hugepages_free * hp_page_mib) / 256) * 256 : 0;
        uint64_t need_pages = hp_page_mib ? (desired_mem + hp_page_mib - 1) / hp_page_mib : 0;
        const bool hp_dir_exists = dir_exists("/dev/hugepages");
        const bool hp_dir_writable = hp_dir_exists && ::access("/dev/hugepages", R_OK | W_OK | X_OK) == 0;
        // If hugepages are pre-allocated and cover >= 2 GiB (and at least 75% of desired memory),
        // snap down to the pool so we don't waste the entire pool AND duplicate it in anonymous RAM.
        if (hp_page_mib >= 2 && h.hugepage_size_kib == 2048 && hp_dir_writable &&
            h.hugepages_free < need_pages && hp_free_mib >= 2048 &&
            (s.memory_mib == 0 || hp_free_mib * 4 >= desired_mem * 3)) {
            p.warnings.push_back(fmt("aligned guest memory from %llu MiB down to %llu MiB to fit the free 2M hugepages pool (avoids wasting %llu MiB of reserved hugepages)",
                                     static_cast<unsigned long long>(desired_mem),
                                     static_cast<unsigned long long>(hp_free_mib),
                                     static_cast<unsigned long long>(hp_free_mib)));
            desired_mem = hp_free_mib;
            p.memory_mib = static_cast<int>(desired_mem);
            need_pages = (desired_mem + hp_page_mib - 1) / hp_page_mib;
        }
        if (hp_page_mib >= 2 && h.hugepage_size_kib == 2048 && hp_dir_writable && h.hugepages_free >= need_pages && need_pages > 0) {
            p.hugepages = true;
            p.memory_backend_kind = "hugepages";
        } else if (hp_dir_exists && !hp_dir_writable && h.hugepages_free >= need_pages && need_pages > 0) {
            p.warnings.push_back("hugepages pool is ready, but /dev/hugepages is not writable by this user; falling back to anonymous RAM (run with group hugepages or chmod/chown /dev/hugepages to use it)");
        } else if (s.hugepages == 1) {
            p.warnings.push_back(fmt("hugepages requested but unavailable (need %llu 2M pages, free %llu, /dev/hugepages %s); using anonymous RAM",
                                     static_cast<unsigned long long>(need_pages), static_cast<unsigned long long>(h.hugepages_free),
                                     hp_dir_exists ? "present" : "missing"));
        } else {
            p.warnings.push_back(fmt("hugepages pool is empty (0 planned 2M pages); using anonymous RAM. Run 'hayate tune --hugepages' to allocate a pool"));
        }
    }

    // ---- Storage ----
    p.cache = s.cache;
    if (p.cache.empty() || p.cache == "auto") p.cache = "writeback";
    if (p.cache == "unsafe") p.warnings.push_back("cache=unsafe ignores guest flushes; a power loss can corrupt the VM disk. Prefer writeback");
    if (s.install && p.disk_bus == "nvme") p.warnings.push_back("If macOS installation stalls or returns to Recovery, retry with --disk-bus sata (AHCI)");
    if (p.cache != "none" && p.cache != "writeback" && p.cache != "unsafe") {
        p.warnings.push_back("unknown cache mode '" + p.cache + "'; using 'writeback'");
        p.cache = "writeback";
    }
    bool qemu_supports_uring = true;
    int qmaj = 0, qmin = 0;
    if (parse_qemu_version(h.qemu_version, qmaj, qmin)) {
        if (qmaj < 5) qemu_supports_uring = false;
    }
    p.aio = s.aio;
    if (p.aio.empty() || p.aio == "auto") p.aio = (p.cache == "writeback" || !qemu_supports_uring) ? "threads" : "io_uring";
    if (p.aio != "io_uring" && p.aio != "threads") {
        p.warnings.push_back("unknown aio mode '" + p.aio + "'; using 'threads'");
        p.aio = "threads";
    }
    if (p.aio == "io_uring" && !qemu_supports_uring) {
        p.warnings.push_back("QEMU is older than 5.0; falling back from io_uring to threads");
        p.aio = "threads";
    }
    p.io_uring = p.aio == "io_uring";
    if (h.disk_rotational && p.cache == "none") {
        p.warnings.push_back("VM disk lives on a rotational HDD (" + (h.disk_device.empty() ? std::string("?") : h.disk_device) +
                             "); cache=none causes ~50-85 ms random I/O stalls. Use cache=writeback and aio=threads");
    }
    if (h.disk_rotational && p.aio == "io_uring") {
        p.warnings.push_back("io_uring with random 4K I/O on a rotational HDD is slow; use aio=threads");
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
    if (s.vm_dir.empty()) p.errors.push_back("vm_dir is required");
    if (s.opencore.empty()) p.errors.push_back("opencore image path is required (see 'hayate setup')");
    else if (!path_exists(s.opencore)) p.errors.push_back("OpenCore image not found: " + s.opencore);
    if (s.ovmf_code.empty()) p.errors.push_back("OVMF code path is required (see 'hayate setup')");
    else if (!path_exists(s.ovmf_code)) p.errors.push_back("OVMF code file not found: " + s.ovmf_code);
    if (s.ovmf_vars.empty()) p.errors.push_back("OVMF vars path is required (see 'hayate setup')");
    else if (!path_exists(s.ovmf_vars)) p.errors.push_back("OVMF vars file not found: " + s.ovmf_vars);
    if (s.disk.empty()) p.errors.push_back("macOS disk image path is required");
    else if (!path_exists(s.disk)) p.errors.push_back("macOS disk image not found: " + s.disk);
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
    if (!h.has_avx2) p.warnings.push_back("host CPU does not expose AVX2; macOS Ventura and newer will not boot");
    if (h.nvidia_gpu) p.warnings.push_back("host GPU is NVIDIA; macOS has no modern NVIDIA driver, GPU acceleration is unavailable (using " + p.gpu + ")");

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
        if (h.has_nonstop_tsc || (!h.has_svm && !h.has_vmx)) cpu_flags += ",+invtsc";
        cpu_flags += ",vmware-cpuid-freq=on,+ssse3,+sse4.2,+popcnt,+avx,+aes,+xsave,+xsaveopt";
        if (h.has_avx2) cpu_flags += ",+avx2";
        if (h.has_fma) cpu_flags += ",+fma";
        if (h.has_bmi1) cpu_flags += ",+bmi1";
        if (h.has_bmi2) cpu_flags += ",+bmi2";
        if (h.has_f16c) cpu_flags += ",+f16c";
        if (h.has_movbe) cpu_flags += ",+movbe";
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
                        p.memory_mib, std::max(1, p.vcpus)));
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
        a.push_back("-object"); a.push_back("iothread,id=io1");
        a.push_back("-drive"); a.push_back(hdd_drive);
        a.push_back("-device"); a.push_back(fmt("virtio-blk-pci,drive=MacHDD,iothread=io1,num-queues=%d", std::max(1, p.vcpus)));
    } else if (p.disk_bus == "nvme") {
        a.push_back("-drive"); a.push_back(hdd_drive);
        const int ioq = std::clamp(p.vcpus, 1, 64);
        a.push_back("-device"); a.push_back(fmt("nvme,drive=MacHDD,serial=HAYATE0001,max_ioqpairs=%d", ioq));
    } else {
        a.push_back("-drive"); a.push_back(hdd_drive);
        a.push_back("-device"); a.push_back("ide-hd,bus=sata.4,drive=MacHDD");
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
    w.kv("memory_mib", p.memory_mib);
    w.kv("cpu_arg", p.cpu_arg);
    w.key("memory_backend").begin_object();
    w.kv("kind", p.memory_backend_kind).kv("hugepages", p.hugepages).end_object();
    w.kv("cache", p.cache).kv("aio", p.aio).kv("io_uring", p.io_uring);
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
    if (parse_i64(a.get("cpus", "0"), v) && v > 0) s.cpus = static_cast<int>(v);
    if (parse_i64(a.get("memory", "0"), v) && v > 0) s.memory_mib = static_cast<int>(v);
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
