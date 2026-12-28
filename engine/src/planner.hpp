#pragma once
#include "probe.hpp"
#include "util.hpp"
#include <string>
#include <vector>

namespace hayate {

struct PlanSpec {
    std::string name = "macos";
    std::string profile = "kaze";
    int cpus = 0;        // 0 = auto
    int memory_mib = 0;  // 0 = auto
    bool install = false;
    std::string vm_dir;
    std::string disk;
    std::string opencore;
    std::string ovmf_code;
    std::string ovmf_vars;
    std::string base_system;
    std::string qemu_bin;   // empty -> detected / qemu-system-x86_64
    std::string gpu = "vmware-svga";
    std::string resolution = "1920x1080"; // WxH (applied via VGA EDID/xres/yres)
    std::string vnc = "127.0.0.1:0";
    int ssh_port = 2222;
    int guest_ssh_port = 22;
    int audio = -1;     // -1 auto, 0 off, 1 on
    std::string audio_backend = "auto";  // auto | pipewire | pa | alsa | none
    std::string audio_device = "usb-audio"; // usb-audio | hda | both
    std::string display = "vnc";         // vnc | gtk | sdl
    std::string keymap;                  // optional QEMU -k layout (e.g. en-us, ru)
    std::string mouse = "tablet";        // tablet (absolute + wheel) | mouse (relative) | both
    int hugepages = -1; // -1 auto, 0 off, 1 on
    std::string cache = "auto";
    std::string aio = "auto";
    std::string disk_bus = "sata";   // sata | nvme | virtio
    std::string cpu_model = "macos"; // macos | host

    std::vector<std::string> extra_args;
};

struct Plan {
    std::string name;
    std::string profile;
    std::string qemu_bin;
    std::string cpu_arg;
    std::string memory_backend_kind = "ram";
    std::string cache;
    std::string aio;
    std::string disk_bus;
    std::string gpu;
    std::string resolution = "1920x1080";
    std::string display = "vnc";
    std::string vnc;
    std::string keymap;
    std::string mouse = "tablet";
    std::string audio_backend = "none";
    std::string audio_device = "usb-audio";
    std::string qmp_socket;
    std::string ssh_hostfwd_bind = "127.0.0.1";
    std::string affinity_mode = "vcpu";
    std::string created_at;

    int vcpus = 0;
    int memory_mib = 0;
    int ssh_port = 2222;
    int guest_ssh_port = 22;
    bool hugepages = false;
    bool memory_auto = false;
    bool audio = false;
    bool io_uring = false;
    Storage storage;

    std::vector<std::string> argv;
    std::vector<std::string> warnings;
    std::vector<std::string> errors;
    std::vector<std::vector<int>> vcpu_cpus;
    std::vector<int> emulator_cpus;
    std::vector<int> iothread_cpus;

    int host_cores = 0;
    int host_logical = 0;
    int host_threads_per_core = 1;
    uint64_t host_mem_total_mib = 0;
    uint64_t host_mem_available_mib = 0;
    uint64_t host_reserve_mib = 0;
    int cpu_quota = 0;
};

Plan build_plan(const Host& h, const PlanSpec& s);
Plan build_plan(const Host& h, const PlanSpec& s, const Storage& storage, bool uring_available);
std::string plan_to_json(const Plan& p);
PlanSpec spec_from_args(const Args& a);

} // namespace hayate
