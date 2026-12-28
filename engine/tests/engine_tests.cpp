#include "cache.hpp"
#include "json.hpp"
#include "memopt.hpp"
#include "planner.hpp"
#include "probe.hpp"
#include "qmp.hpp"
#include "scheduler.hpp"
#include "util.hpp"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <filesystem>
#include <sched.h>
#include <string>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#include <vector>

using namespace hayate;

static int g_failures = 0;
#define CHECK(cond) do { if (!(cond)) { std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); ++g_failures; } } while (0)
#define CHECK_EQ(a, b) do { auto _a = (a); auto _b = (b); if (!(_a == _b)) { std::fprintf(stderr, "FAIL %s:%d: %s == %s\n", __FILE__, __LINE__, #a, #b); ++g_failures; } } while (0)

static void test_json() {
    JsonWriter w;
    w.begin_object();
    w.kv("name", "hayate \"疾風\"\n").kv("n", 42).kv("neg", -7).kv("ok", true);
    w.key("arr").begin_array().number(1).string("two").boolean(false).null().end_array();
    w.key("nested").begin_object().kv("k", "v").end_object();
    w.end_object();
    std::string s = w.take();
    JsonValue v = json_parse(s);
    CHECK(v.is_object());
    CHECK_EQ(v.at("name").as_string(), std::string("hayate \"疾風\"\n"));
    CHECK_EQ(v.at("n").as_int(), 42);
    CHECK_EQ(v.at("neg").as_int(), -7);
    CHECK_EQ(v.at("ok").as_bool(), true);
    CHECK_EQ(v.at("arr").as_array().size(), size_t(4));
    CHECK_EQ(v.at("nested").at("k").as_string(), std::string("v"));

    // roundtrip dump
    JsonValue v2 = json_parse(v.dump());
    CHECK_EQ(v2.at("arr").as_array()[1].as_string(), std::string("two"));

    bool threw = false;
    try { (void)json_parse("{bad json}"); } catch (const JsonError&) { threw = true; }
    CHECK(threw);

    bool threw2 = false;
    try { w.string("x"); } catch (const JsonError&) { threw2 = true; } // writing to already-finished root
    CHECK(threw2);
}

static void test_cpu_list() {
    auto v = parse_cpu_list("0-3,8,10-11");
    CHECK_EQ(v.size(), size_t(7));
    CHECK_EQ(v[4], 8);
    CHECK_EQ(v[6], 11);
    CHECK_EQ(parse_cpu_list("").size(), size_t(0));
    CHECK_EQ(parse_cpu_list("5").size(), size_t(1));
}

static void test_probe() {
    const auto scheduling = probe_host(ProbeScope::Scheduling);
    Host h = probe_host();
    CHECK_EQ(scheduling.cpu_model, h.cpu_model);
    CHECK_EQ(scheduling.logical_cpus, h.logical_cpus);
    CHECK_EQ(scheduling.mem_total_kib, h.mem_total_kib);
    CHECK_EQ(scheduling.kvm_device, h.kvm_device);
    CHECK(!h.tools.empty());
    CHECK(!h.os_pretty.empty());
    CHECK(h.logical_cpus > 0);
    CHECK(!h.cores.empty());
    cpu_set_t allowed;
    if (::sched_getaffinity(0, sizeof(allowed), &allowed) == 0) {
        CHECK_EQ(h.logical_cpus, CPU_COUNT(&allowed));
        for (const auto& core : h.cores) {
            for (int cpu : core.threads) CHECK(CPU_ISSET(cpu, &allowed));
        }
    }
    CHECK(h.mem_total_kib > 0);
    CHECK(h.mem_available_kib > 0);
    CHECK(h.mem_available_kib <= h.mem_total_kib);
    CHECK_EQ(h.hugepage_size_kib, uint64_t(2048));
    std::string j = host_to_json(h);
    JsonValue v = json_parse(j);
    CHECK(v.at("cpu").at("cores").as_int() >= 1);
    CHECK(v.at("cpu").at("flags").find("fma") != nullptr);
    CHECK(v.at("cpu").at("flags").find("bmi2") != nullptr);
    CHECK(v.at("cpu").at("flags").find("nonstop_tsc") != nullptr);
    CHECK(v.at("hugepages").find("total_1g") != nullptr);
    CHECK(v.at("kvm").find("report_ignored_msrs") != nullptr);
    CHECK(v.at("tools").is_object());
}

static std::string make_tmpdir() {
    static const std::string dir = [] {
        char pattern[] = "/tmp/hayate-engine-test-XXXXXX";
        if (!::mkdtemp(pattern)) std::exit(1);
        return std::string(pattern);
    }();
    return dir;
}

static void touch(const std::string& p) {
    int fd = ::open(p.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd >= 0) ::close(fd);
}

static void test_storage() {
    const auto state = make_tmpdir() + "/state";
    const auto stale = state + ".tmp." + std::to_string(::getpid());
    CHECK(write_file_atomic(state, "old"));
    CHECK(::symlink(state.c_str(), stale.c_str()) == 0);
    CHECK(write_file_atomic(state, "new"));
    CHECK_EQ(read_file(state), "new");
    CHECK_EQ(read_symlink(stale), state);
    struct stat mode{};
    CHECK(::stat(state.c_str(), &mode) == 0 && (mode.st_mode & 0777) == 0600);
    CHECK(!write_file_atomic(make_tmpdir(), "invalid"));
    CHECK_EQ(read_file(state), "new");
    const auto root = make_tmpdir() + "/sys";
    for (const std::string device : {"nvme0n1", "sda", "sdb", "loop0"}) {
        CHECK(mkdir_p(root + "/" + device + "/queue"));
        CHECK(write_file_atomic(root + "/" + device + "/queue/rotational", device == "sda" ? "1" : "0"));
    }
    CHECK(mkdir_p(root + "/nvme0n1/nvme0n1p2"));
    touch(root + "/nvme0n1/nvme0n1p2/partition");
    CHECK(::symlink("nvme0n1/nvme0n1p2", (root + "/nvme0n1p2").c_str()) == 0);
    CHECK(mkdir_p(root + "/dm-0/slaves/nvme0n1p2"));
    CHECK_EQ(block_kind("dm-0", root), "nvme");
    CHECK_EQ(block_kind("sdb", root), "ssd");
    CHECK_EQ(block_kind("loop0", root), "unknown");
    CHECK_EQ(block_kind("absent", root), "unknown");
    CHECK(mkdir_p(root + "/dm-0/slaves/sda"));
    CHECK_EQ(block_kind("dm-0", root), "hdd");
    const auto link = root + "/image link";
    CHECK(::symlink("sda/queue/rotational", link.c_str()) == 0);
    const auto storage = probe_storage(link);
    CHECK(storage.total_bytes > 0);
    CHECK_EQ(storage.total_bytes, probe_storage(root).total_bytes);
    CHECK_EQ(probe_storage(root + "/absent").kind, "unknown");
}

static void test_resource_limits() {
    const auto root = make_tmpdir() + "/groups";
    Host host;
    host.mem_total_kib = 32ULL << 20;
    host.mem_available_kib = 16ULL << 20;
    CHECK(write_file_atomic(root + "/app/cpu.max", "250000 100000"));
    CHECK(write_file_atomic(root + "/app/child/cpu.max", "max 100000"));
    CHECK(write_file_atomic(root + "/app/memory.max", "8589934592"));
    CHECK(write_file_atomic(root + "/app/memory.current", "5368709120"));
    CHECK(write_file_atomic(root + "/app/child/memory.max", "4294967296"));
    CHECK(write_file_atomic(root + "/app/child/memory.current", "0"));
    apply_cgroup_limits(host, root, "/app/child");
    CHECK_EQ(host.cpu_quota, 2);
    CHECK_EQ(host.memory_total_mib(), 4096);
    CHECK_EQ(host.memory_available_mib(), 3072);
    host.hugepage_size_kib = 2048;
    host.hugepages_writable = true;
    host.hugepages_free = 4096;
    CHECK(write_file_atomic(root + "/app/hugetlb.2MB.max", "4294967296"));
    CHECK(write_file_atomic(root + "/app/hugetlb.2MB.current", "1073741824"));
    CHECK(write_file_atomic(root + "/app/child/hugetlb.2MB.max", "max"));
    CHECK(write_file_atomic(root + "/app/memory.high", "7516192768"));
    CHECK(write_file_atomic(root + "/app/child/memory.high", "max"));
    apply_cgroup_limits(host, root, "/app/child");
    CHECK_EQ(host.memory_available_mib(), 3072);
    CHECK_EQ(host.auto_available_mib(), 2048ULL);
    CHECK_EQ(host.hugepages_available_mib(), 3072ULL);
    CHECK(write_file_atomic(root + "/app/child/hugetlb.2MB.max", "0"));
    CHECK(write_file_atomic(root + "/app/child/hugetlb.2MB.current", "0"));
    CHECK(write_file_atomic(root + "/app/child/cpu.max", "50000 100000"));
    CHECK(write_file_atomic(root + "/app/child/memory.current", "4294967297"));
    apply_cgroup_limits(host, root, "/app/child");
    CHECK_EQ(host.cpu_quota, 1);
    CHECK_EQ(host.memory_available_mib(), 0);
    CHECK_EQ(host.hugepages_available_mib(), 0ULL);
    const auto drm = make_tmpdir() + "/drm";
    probe_drm(host, drm);
    CHECK(host.gpu_vendors.empty());
    CHECK(write_file_atomic(drm + "/card0/device/vendor", "0x8086"));
    CHECK(write_file_atomic(drm + "/card1/device/vendor", "0x1002"));
    CHECK(write_file_atomic(drm + "/card1-HDMI-A-1/device/vendor", "0x10de"));
    probe_drm(host, drm);
    CHECK(!host.nvidia_gpu);
    CHECK_EQ(host.gpu_vendors, (std::vector<std::string>{"Intel", "AMD"}));
    CHECK(write_file_atomic(drm + "/card2/device/vendor", "0x10de"));
    CHECK(write_file_atomic(drm + "/card3/device/vendor", "0xabcd"));
    host.nvidia_gpu = true;
    probe_drm(host, drm);
    CHECK(host.nvidia_gpu);
    CHECK_EQ(host.drm_card, "card2");
    CHECK_EQ(host.gpu_vendors, (std::vector<std::string>{"Intel", "AMD", "NVIDIA", "unknown"}));
    CHECK_EQ(json_parse(host_to_json(host)).at("gpu").at("vendors").as_array().size(), size_t(4));
}

static void test_planner() {
    Host h = probe_host();
    h.cpu_quota = 0;
    h.cpu_pressure = 0;
    h.memory_pressure = 0;
    h.high_available_kib = UINT64_MAX;
    h.hugepages_writable = false;
    h.hugepage_limit_mib = UINT64_MAX;
    h.mem_total_kib = 16384 * 1024;
    h.mem_available_kib = 12288 * 1024;
    std::string dir = make_tmpdir();
    touch(dir + "/opencore.qcow2");
    touch(dir + "/code.fd");
    touch(dir + "/vars.fd");
    touch(dir + "/disk.qcow2");

    PlanSpec s;
    s.name = "unit";
    s.vm_dir = dir;
    s.disk = dir + "/disk.qcow2";
    s.opencore = dir + "/opencore.qcow2";
    s.ovmf_code = dir + "/code.fd";
    s.ovmf_vars = dir + "/vars.fd";
    s.profile = "kaze";
    s.audio = 0;
    Plan p = build_plan(h, s);
    CHECK(p.errors.empty());
    CHECK(p.vcpus >= 1 && p.vcpus <= static_cast<int>(h.cores.size()));
    CHECK(p.memory_mib >= 512);
    CHECK(p.memory_mib <= h.memory_available_mib() - 2048 + 256);
    {
        auto desktop = h;
        desktop.cores.clear();
        desktop.threads_per_core = 1;
        for (int count = 1; count <= 8; ++count) {
            desktop.cores.push_back({0, count - 1, {count - 1}});
            desktop.logical_cpus = count;
            const int expected[] = {1, 2, 3, 3, 4, 5, 6, 6};
            CHECK_EQ(build_plan(desktop, s).vcpus, expected[count - 1]);
        }
        auto explicit_cpus = s;
        explicit_cpus.cpus = 8;
        CHECK_EQ(build_plan(desktop, explicit_cpus).vcpus, 8);
        for (int core = 8; core < 16; ++core) desktop.cores.push_back({1, core, {core, core + 16}});
        desktop.logical_cpus = 24;
        desktop.threads_per_core = 2;
        CHECK_EQ(build_plan(desktop, s).vcpus, 14);
        desktop.cpu_pressure = 35;
        CHECK_EQ(build_plan(desktop, s).vcpus, 13);
        desktop.cpu_quota = 1;
        CHECK_EQ(build_plan(desktop, explicit_cpus).vcpus, 1);
        CHECK_EQ(build_plan(desktop, s).vcpus, 1);
        desktop.has_avx = desktop.has_xsave = desktop.has_aes = false;
        desktop.has_fma = desktop.has_avx2 = true;
        const auto old_cpu = build_plan(desktop, s);
        CHECK(old_cpu.cpu_arg.find(",-avx2") != std::string::npos);
        CHECK(old_cpu.cpu_arg.find(",-fma") != std::string::npos);
        CHECK(old_cpu.cpu_arg.find(",-aes") != std::string::npos);
    }
    {
        auto constrained = h;
        for (uint64_t available : {0, 1536, 2048, 3071}) {
            constrained.mem_available_kib = available * 1024;
            CHECK(!build_plan(constrained, s).errors.empty());
        }
        constrained.mem_available_kib = 3072 * 1024;
        const auto minimal = build_plan(constrained, s);
        CHECK(minimal.errors.empty());
        CHECK_EQ(minimal.memory_mib, 1024);
        CHECK(json_parse(plan_to_json(minimal)).at("memory_auto").as_bool());
        auto small = s;
        small.memory_mib = 768;
        constrained.mem_available_kib = (2048 + 767) * 1024;
        CHECK(!build_plan(constrained, small).errors.empty());
        constrained.mem_available_kib += 1024;
        CHECK(build_plan(constrained, small).errors.empty());
        small.memory_mib = 256;
        CHECK_EQ(build_plan(constrained, small).memory_mib, 256);
        CHECK(!build_plan(constrained, small).memory_auto);
        constrained.mem_total_kib = 32ULL << 20;
        constrained.mem_available_kib = 10ULL << 20;
        CHECK_EQ(build_plan(constrained, s).memory_mib, 6144);
        constrained.memory_pressure = 3;
        CHECK_EQ(build_plan(constrained, s).memory_mib, 5120);
        constrained.high_available_kib = 8ULL << 20;
        CHECK_EQ(build_plan(constrained, s).memory_mib, 3072);
        small.memory_mib = 7168;
        CHECK_EQ(build_plan(constrained, small).memory_mib, 7168);
        constrained.hugepages_writable = true;
        constrained.hugepage_size_kib = 2048;
        constrained.hugepages_free = 4096;
        constrained.hugepages_reserved = 512;
        constrained.mem_available_kib = 3ULL << 20;
        const auto pooled = build_plan(constrained, s);
        CHECK(pooled.errors.empty());
        CHECK(pooled.hugepages);
        CHECK_EQ(pooled.host_reserve_mib, Host::min_reserve_mib);
        CHECK_EQ(pooled.memory_mib, 7168);
        auto light = s;
        light.profile = "shizuku";
        const auto light_plan = build_plan(constrained, light);
        CHECK(light_plan.errors.empty());
        CHECK(light_plan.hugepages);
        CHECK_EQ(light_plan.memory_mib, 4096);
        light.hugepages = 0;
        CHECK(!build_plan(constrained, light).errors.empty());
        light.hugepages = -1;
        constrained.hugepages_reserved = 2049;
        CHECK(!build_plan(constrained, light).hugepages);
        constrained.hugepages_reserved = 4097;
        CHECK_EQ(constrained.hugepages_available_mib(), uint64_t(0));
        CHECK(!build_plan(constrained, s).errors.empty());
    }
    CHECK_EQ(p.vcpu_cpus.size(), static_cast<size_t>(p.vcpus));
    CHECK(!p.argv.empty());
    CHECK_EQ(p.argv[0], p.qemu_bin);
    auto has_arg = [&](const std::string& needle) {
        for (auto& a : p.argv) if (a.find(needle) != std::string::npos) return true;
        return false;
    };
    CHECK(has_arg("-accel")); CHECK(has_arg("kvm"));
    CHECK(has_arg("max-ram-below-4g=1G"));
    CHECK(has_arg("isa-applesmc,osk="));
    CHECK(has_arg("vmware-svga"));
    CHECK(has_arg("OpenCoreBoot"));
    CHECK(has_arg("MacHDD"));
    {
        auto installer = s;
        installer.base_system = s.disk;
        const auto install_plan = build_plan(h, installer);
        const auto media = "id=BaseSystem,if=none,snapshot=on,format=raw,file=" + s.disk;
        CHECK(std::find(install_plan.argv.begin(), install_plan.argv.end(), media) != install_plan.argv.end());
    }
    CHECK(has_arg("qmp.sock"));
    CHECK(has_arg("hostfwd=tcp:127.0.0.1:2222-:22"));
    {
        auto invalid = s;
        invalid.ssh_port = 0;
        CHECK(!build_plan(h, invalid).errors.empty());
        invalid.ssh_port = 2222;
        invalid.guest_ssh_port = 65536;
        CHECK(!build_plan(h, invalid).errors.empty());
    }
    // The default profile uses hugepages when the host pool allows it and falls
    // back to anonymous RAM otherwise; assert the backend matches the plan flag
    // instead of assuming the test host has no hugepage pool.
    if (p.hugepages) {
        CHECK(has_arg("memory-backend-file,id=ram,size="));
    } else {
        CHECK(has_arg("memory-backend-ram,id=ram,size="));
    }
    CHECK(!has_arg("hda-duplex"));
    // -vga none must precede vmware-svga device
    bool vga_none = false, vmware = false;
    for (size_t i = 0; i < p.argv.size(); ++i) {
        if (p.argv[i] == "-vga" && i + 1 < p.argv.size() && p.argv[i + 1] == "none") vga_none = true;
        if (p.argv[i].rfind("vmware-svga", 0) == 0) { vmware = true; CHECK(vga_none); }
    }
    CHECK(vga_none && vmware);

    // hayate profile: full affinity when SMT available
    if (h.threads_per_core >= 2) {
        PlanSpec hs = s; hs.profile = "hayate";
        Plan hp = build_plan(h, hs);
        CHECK(hp.errors.empty());
        CHECK_EQ(hp.affinity_mode, std::string("full"));
        CHECK(!hp.emulator_cpus.empty());
        CHECK(!hp.iothread_cpus.empty());
        // emulator set must not overlap vcpu primary cpus
        for (auto& vc : hp.vcpu_cpus) for (int c : vc) {
            for (int e : hp.emulator_cpus) CHECK(c != e);
        }
    }

    // shizuku: low footprint + KSM mem-merge + leaner USB bus
    {
        PlanSpec ss = s; ss.profile = "shizuku";
        Plan sp = build_plan(h, ss);
        CHECK(sp.errors.empty());
        CHECK(sp.vcpus <= 2);
        CHECK(sp.memory_mib <= 4096);
        CHECK(!sp.hugepages);
        CHECK_EQ(sp.cache, std::string("writeback"));
        bool has_ksm = false, has_ehci = false;
        for (auto& a : sp.argv) {
            if (a.find("mem-merge=on") != std::string::npos) has_ksm = true;
            if (a.find("usb-ehci") != std::string::npos) has_ehci = true;
        }
        CHECK(has_ksm);
        CHECK(!has_ehci);
        ss.disk_bus = "virtio";
        const auto quiet = build_plan(h, ss);
        CHECK_EQ(std::count(quiet.argv.begin(), quiet.argv.end(), "iothread,id=io1,poll-max-ns=0"), 1);
    }

    // explicit huge vcpus gets clamped
    {
        PlanSpec big = s; big.cpus = static_cast<int>(h.cores.size()) + 50;
        Plan bp = build_plan(h, big);
        CHECK_EQ(bp.vcpus, static_cast<int>(h.cores.size()));
        CHECK(!bp.warnings.empty());
    }

    // nvme disk bus uses native macOS IONVMeFamily device
    {
        PlanSpec ns = s; ns.disk_bus = "nvme";
        Plan np = build_plan(h, ns);
        CHECK(np.errors.empty());
        CHECK_EQ(np.disk_bus, std::string("nvme"));
        bool has_nvme = false;
        for (auto& a : np.argv) if (a.find("nvme,drive=MacHDD,serial=HAYATE0001") != std::string::npos) has_nvme = true;
        CHECK(has_nvme);
    }

    // macOS CPU flags expose host-supported SIMD/TSC features for Zen 3 / modern hosts
    {
        CHECK(p.cpu_arg.find("Skylake-Client,-hle,-rtm,kvm=on,vendor=GenuineIntel") != std::string::npos);
        if (h.has_avx2) CHECK(p.cpu_arg.find("+avx2") != std::string::npos);
        if (h.has_fma) CHECK(p.cpu_arg.find("+fma") != std::string::npos);
        if (h.has_bmi1) CHECK(p.cpu_arg.find("+bmi1") != std::string::npos);
        if (h.has_bmi2) CHECK(p.cpu_arg.find("+bmi2") != std::string::npos);
        if (h.has_f16c) CHECK(p.cpu_arg.find("+f16c") != std::string::npos);
        if (h.has_movbe) CHECK(p.cpu_arg.find("+movbe") != std::string::npos);
        if (h.has_nonstop_tsc) CHECK(p.cpu_arg.find("+invtsc") != std::string::npos);
    }

    // cpu_model=host emits warning
    {
        PlanSpec hs = s; hs.cpu_model = "host";
        Plan hp = build_plan(h, hs);
        CHECK_EQ(hp.cpu_arg, std::string("host"));
        CHECK(!hp.warnings.empty());
    }

    // forced hugepages with empty pool falls back cleanly with warning
    if (h.hugepages_free == 0) {
        PlanSpec hps = s; hps.hugepages = 1;
        Plan hpp = build_plan(h, hps);
        CHECK(hpp.errors.empty());
        CHECK(!hpp.hugepages);
        CHECK(!hpp.warnings.empty());
    }

    // missing disk is an error
    {
        PlanSpec bad = s; bad.disk = dir + "/nope.img";
        Plan bp = build_plan(h, bad);
        CHECK(!bp.errors.empty());
        bad.disk = dir;
        CHECK(!build_plan(h, bad).errors.empty());
    }

    // json shape
    std::string j = plan_to_json(p);
    JsonValue pv = json_parse(j);
    CHECK(pv.at("argv").is_array());
    CHECK_EQ(pv.at("vcpus").as_int(), static_cast<int64_t>(p.vcpus));
    CHECK(pv.at("affinity").at("vcpu").is_array());
    CHECK_EQ(pv.at("affinity").at("vcpu").as_array().size(), static_cast<size_t>(p.vcpus));

    // boot/io/audio/input flags
    {
        PlanSpec as = s;
        as.profile = "hayate";
        as.disk_bus = "nvme";
        as.audio = 1;
        as.audio_backend = "pipewire";
        as.audio_device = "usb-audio";
        as.display = "gtk";
        as.keymap = "en-us";
        as.mouse = "both";
        Plan ap = build_plan(h, as);
        CHECK(ap.errors.empty());
        CHECK_EQ(ap.audio_backend, std::string("pipewire"));
        CHECK_EQ(ap.audio_device, std::string("usb-audio"));
        CHECK_EQ(ap.display, std::string("gtk"));
        CHECK(ap.vnc.empty());
        CHECK_EQ(ap.mouse, std::string("both"));
        bool has_boot_strict = false, has_l2 = false, has_audiodev = false, has_usb_audio = false;
        bool has_gtk = false, has_keymap = false, has_tablet = false, has_mouse = false, has_xhci_ports = false;
        bool has_ioq = false, has_pit = false;
        for (const auto& tok : ap.argv) {
            if (tok == "menu=off,strict=on") has_boot_strict = true;
            if (tok.find("l2-cache-size=32M") != std::string::npos) has_l2 = true;
            if (tok.find("pipewire,id=audio0,out.frequency=48000,in.frequency=48000") != std::string::npos) has_audiodev = true;
            if (tok == "usb-audio,bus=xhci.0,audiodev=audio0,multi=on") has_usb_audio = true;
            if (tok.find("gtk,gl=off") != std::string::npos) has_gtk = true;
            if (tok == "en-us") has_keymap = true;
            if (tok == "usb-tablet,bus=xhci.0") has_tablet = true;
            if (tok == "usb-mouse,bus=xhci.0") has_mouse = true;
            if (tok == "qemu-xhci,id=xhci,p2=8,p3=8") has_xhci_ports = true;
            if (tok.find("max_ioqpairs=") != std::string::npos) has_ioq = true;
            if (tok == "kvm-pit.lost_tick_policy=discard") has_pit = true;
        }
        CHECK(has_boot_strict);
        CHECK(has_l2);
        CHECK(has_audiodev);
        CHECK(has_usb_audio);
        CHECK(has_gtk);
        CHECK(has_keymap);
        CHECK(has_tablet);
        CHECK(has_mouse);
        CHECK(has_xhci_ports);
        CHECK(has_ioq);
        CHECK(has_pit);
    }

    // audio=0 disables audiodev and audio devices; mouse=mouse omits usb-tablet; virtio sets num-queues
    {
        PlanSpec ns = s;
        ns.audio = 0;
        ns.mouse = "mouse";
        ns.display = "sdl";
        ns.disk_bus = "virtio";
        Plan np = build_plan(h, ns);
        CHECK(np.errors.empty());
        CHECK(np.vnc.empty());
        bool has_audiodev = false, has_usb_audio = false, has_tablet = false;
        bool has_mouse = false, has_sdl = false, has_num_queues = false;
        for (const auto& tok : np.argv) {
            if (tok == "-audiodev") has_audiodev = true;
            if (tok.find("usb-audio") != std::string::npos) has_usb_audio = true;
            if (tok == "usb-tablet,bus=xhci.0") has_tablet = true;
            if (tok == "usb-mouse,bus=xhci.0") has_mouse = true;
            if (tok == "sdl,gl=off") has_sdl = true;
            if (tok.find("num-queues=") != std::string::npos) has_num_queues = true;
        }
        CHECK(!has_audiodev);
        CHECK(!has_usb_audio);
        CHECK(!has_tablet);
        CHECK(has_mouse);
        CHECK(has_sdl);
        CHECK(has_num_queues);
    }

    // gpu=std passes explicit EDID + 1920x1080 resolution with minimal VRAM
    // (macOS std-VGA picks the largest mode that fits VRAM); default mouse is
    // tablet-only (absolute pointer + wheel; a relative usb-mouse drifts).
    {
        PlanSpec rs = s;
        rs.gpu = "std";
        rs.resolution = "1920x1080";
        Plan rp = build_plan(h, rs);
        CHECK(rp.errors.empty());
        CHECK_EQ(rp.resolution, std::string("1920x1080"));
        CHECK_EQ(rp.mouse, std::string("tablet"));
        CHECK_EQ(rp.cache, std::string("writeback"));
        bool has_vga_res = false, has_tablet = false, has_mouse = false, has_ehci = false, has_balloon = false;
        for (const auto& tok : rp.argv) {
            if (tok.find("VGA,vgamem_mb=8,xres=1920,yres=1080,xmax=1920,ymax=1080,edid=on,refresh_rate=60") != std::string::npos) has_vga_res = true;
            if (tok == "usb-tablet,bus=xhci.0") has_tablet = true;
            if (tok == "usb-mouse,bus=xhci.0") has_mouse = true;
            if (tok.find("usb-ehci") != std::string::npos) has_ehci = true;
            if (tok.find("virtio-balloon") != std::string::npos) has_balloon = true;
        }
        CHECK(has_vga_res);
        CHECK(has_tablet);
        CHECK(!has_mouse);
        CHECK(!has_ehci);
        CHECK(!has_balloon);

        // Larger resolution scales VRAM exactly; explicit mouse=both still works.
        PlanSpec big = rs;
        big.resolution = "2560x1440";
        big.mouse = "both";
        Plan bp = build_plan(h, big);
        bool has_big_vga = false, big_tablet = false, big_mouse = false;
        for (const auto& tok : bp.argv) {
            if (tok.find("VGA,vgamem_mb=16,xres=2560,yres=1440,xmax=2560,ymax=1440") != std::string::npos) has_big_vga = true;
            if (tok == "usb-tablet,bus=xhci.0") big_tablet = true;
            if (tok == "usb-mouse,bus=xhci.0") big_mouse = true;
        }
        CHECK(has_big_vga);
        CHECK(big_tablet);
        CHECK(big_mouse);
    }

    {
        for (const std::string kind : {"ssd", "nvme", "hdd", "tmpfs", "unknown"}) {
            Storage storage{kind, "dm-1"};
            const auto automatic = build_plan(h, s, storage, true);
            CHECK_EQ(automatic.cache, "writeback");
            CHECK_EQ(automatic.disk_bus, "sata");
            CHECK_EQ(automatic.io_uring, kind == "ssd" || kind == "nvme");
            CHECK_EQ(automatic.aio, automatic.io_uring ? "io_uring" : "threads");
            const auto serialized = json_parse(plan_to_json(automatic));
            CHECK_EQ(serialized.at("storage").at("kind").as_string(), kind);
            CHECK_EQ(std::count(automatic.argv.begin(), automatic.argv.end(), "ide-hd,bus=sata.4,drive=MacHDD,rotation_rate=1"), automatic.io_uring ? 1 : 0);
            CHECK_EQ(build_plan(h, s, storage, false).aio, "threads");
            auto manual = s;
            manual.aio = "threads";
            CHECK_EQ(build_plan(h, manual, storage, true).aio, "threads");
            manual.cache = "none";
            manual.aio = "io_uring";
            const auto requested = build_plan(h, manual, storage, true);
            CHECK_EQ(requested.cache, "none");
            CHECK_EQ(requested.aio, "io_uring");
            CHECK_EQ(build_plan(h, manual, storage, false).aio, "threads");
            if (kind == "hdd") {
                CHECK(std::any_of(requested.warnings.begin(), requested.warnings.end(), [](const auto& warning) {
                    return warning.find("rotational HDD") != std::string::npos;
                }));
            }
        }
        Storage full{"ssd", "sda", 8ULL << 30, 0};
        CHECK(!build_plan(h, s, full, true).errors.empty());
        full.available_bytes = full.total_bytes;
        full.read_only = true;
        CHECK(!build_plan(h, s, full, false).errors.empty());
        auto invalid = s;
        invalid.disk += ",other";
        touch(invalid.disk);
        CHECK(!build_plan(h, invalid).errors.empty());
        auto deep = s;
        deep.vm_dir = "/" + std::string(sizeof(sockaddr_un::sun_path) - sizeof("/qmp.sock") - 1, 'a');
        CHECK(build_plan(h, deep, {}, false).errors.empty());
        deep.vm_dir += 'a';
        CHECK(!build_plan(h, deep, {}, false).errors.empty());
    }

    // audio_device=both attaches both usb-audio and hda-duplex
    {
        PlanSpec bs = s;
        bs.audio = 1;
        bs.audio_backend = "pa";
        bs.audio_device = "both";
        Plan bp = build_plan(h, bs);
        CHECK(bp.errors.empty());
        bool has_usb_audio = false, has_hda = false;
        for (const auto& tok : bp.argv) {
            if (tok == "usb-audio,bus=xhci.0,audiodev=audio0,multi=on") has_usb_audio = true;
            if (tok == "hda-duplex,audiodev=audio0") has_hda = true;
        }
        CHECK(has_usb_audio);
        CHECK(has_hda);
    }
}

static void test_qmp_full() {
    std::string sock = "/tmp/hayate-qmp-test2-" + std::to_string(::getpid()) + ".sock";
    ::unlink(sock.c_str());
    pid_t child = ::fork();
    CHECK(child >= 0);
    if (child == 0) {
        int lfd = ::socket(AF_UNIX, SOCK_STREAM, 0);
        sockaddr_un addr{};
        addr.sun_family = AF_UNIX;
        std::strncpy(addr.sun_path, sock.c_str(), sizeof(addr.sun_path) - 1);
        if (::bind(lfd, reinterpret_cast<sockaddr*>(&addr), sizeof addr) != 0) _exit(2);
        if (::listen(lfd, 1) != 0) _exit(3);
        int cfd = ::accept(lfd, nullptr, nullptr);
        if (cfd < 0) _exit(4);
        const char* greeting = "{\"QMP\": {\"version\": {\"qemu\": {\"major\": 8, \"minor\": 2, \"micro\": 2}}, \"capabilities\": []}}\r\n";
        (void)!::write(cfd, greeting, std::strlen(greeting));
        char buf[4096];
        std::string acc;
        while (true) {
            ssize_t n = ::read(cfd, buf, sizeof buf);
            if (n <= 0) break;
            acc.append(buf, static_cast<size_t>(n));
            auto nl = acc.find('\n');
            if (nl == std::string::npos) continue;
            std::string line = acc.substr(0, nl);
            acc.erase(0, nl + 1);
            const char* reply = "{\"return\": {}}";
            if (line.find("query-status") != std::string::npos) reply = "{\"return\": {\"status\": \"running\", \"singlestep\": false}}";
            else if (line.find("query-balloon") != std::string::npos) reply = "{\"return\": {\"actual\": 4294967296}}";
            else if (line.find("query-block") != std::string::npos) reply = "{\"return\": [{\"device\": \"MacHDD\", \"type\": \"unknown\"}]}";
            else if (line.find("query-cpus-fast") != std::string::npos) reply = "{\"return\": [{\"cpu-index\": 0, \"thread-id\": 12345}]}";
            else if (line.find("human-monitor-command") != std::string::npos) reply = "{\"return\": \"kvm support: enabled\\r\\n\"}";
            std::string out = std::string(reply) + "\r\n";
            (void)!::write(cfd, out.c_str(), out.size());
            if (line.find("quit") != std::string::npos) break;
        }
        ::close(cfd);
        ::close(lfd);
        ::unlink(sock.c_str());
        _exit(0);
    }
    for (int i = 0; i < 100 && !path_exists(sock); ++i) ::usleep(10 * 1000);
    QmpClient q;
    std::string err;
    CHECK(q.connect(sock, 2000, err));
    CHECK(q.negotiate(err));
    std::string status;
    CHECK(q.query_status(status, err));
    CHECK(status.find("\"running\"") != std::string::npos);

    uint64_t balloon_bytes = 0;
    CHECK(q.query_balloon(balloon_bytes, err));
    CHECK_EQ(balloon_bytes, uint64_t(4294967296ULL));
    CHECK(q.set_balloon(2147483648ULL, err));

    std::string block_json;
    CHECK(q.query_block(block_json, err));
    CHECK(block_json.find("MacHDD") != std::string::npos);

    std::string cpus_json;
    CHECK(q.query_cpus_fast(cpus_json, err));
    CHECK(cpus_json.find("12345") != std::string::npos);

    CHECK(q.screendump("/tmp/hayate-screendump.ppm", err));
    CHECK(q.system_powerdown(err));
    CHECK(q.system_reset(err));
    CHECK(q.send_key({"ctrl", "alt", "delete"}, err));

    std::string hmp_out;
    CHECK(q.human_monitor_command("info kvm", hmp_out, err));
    CHECK(hmp_out.find("kvm support: enabled") != std::string::npos);

    CHECK(q.quit(err));
    ::waitpid(child, nullptr, 0);
    ::unlink(sock.c_str());
    CHECK(!QmpClient().connect("/tmp/definitely-missing-qmp.sock", 200, err));
}

static void test_memopt() {
    MemOptReport r = probe_memopt(::getpid());
    CHECK(r.mem_total_kib > 0);
    CHECK(r.mem_available_kib > 0);
    CHECK(r.process.found);
    CHECK_EQ(r.process.pid, static_cast<int>(::getpid()));
    CHECK(r.process.vm_rss_kib > 0);
    CHECK(r.process.threads >= 1);

    std::string j = memopt_to_json(r);
    JsonValue v = json_parse(j);
    CHECK(v.at("memory").is_object());
    CHECK(v.at("ksm").is_object());
    CHECK(v.at("zram").is_array());
    CHECK(v.at("zswap").is_object());
    CHECK(v.at("thp").is_object());
    CHECK(v.at("process").at("found").as_bool());
    CHECK(v.at("recommendations").is_array());
}

static void test_scheduler() {
    LatencyReport r = analyze_latency();
    CHECK(r.physical_cores >= 1);
    CHECK(r.logical_cpus >= r.physical_cores);
    CHECK(r.jitter_score >= 0 && r.jitter_score <= 100);
    CHECK(!r.grade.empty());
    CHECK(!r.recommended_vcpu_cpus.empty());

    std::string j = latency_to_json(r);
    JsonValue v = json_parse(j);
    CHECK(v.at("jitter_score").is_int());
    CHECK(v.at("l3_groups").is_array());
    CHECK(v.at("cpufreq").is_object());
    CHECK(v.at("recommended_vcpu_cpus").is_array());
    CHECK(v.at("recommended_host_cpus").is_array());
    CHECK(v.at("findings").is_array());
    CHECK(v.at("actions").is_array());

    // Verify jitter scoring monotonicity.
    LatencyReport ideal;
    ideal.kvm_device = true;
    ideal.cpu_vendor = "AuthenticAMD";
    ideal.kvm_ignore_msrs = "Y";
    ideal.kvm_report_ignored_msrs = "N";
    ideal.cpufreq.available = true;
    ideal.cpufreq.current_governor = "performance";
    ideal.hugepages_2m_total = 4096;
    ideal.thp_enabled = "madvise";
    ideal.has_nonstop_tsc = true;
    CHECK(v.at("io_uring_ready").is_bool());
    CHECK_EQ(compute_jitter_score(ideal), 100);
    ideal.hugepages_2m_total = 0;
    CHECK_EQ(compute_jitter_score(ideal), 100);
    CHECK_EQ(latency_grade(100), std::string("A"));

    LatencyReport poor = ideal;
    poor.kvm_device = false;
    poor.kvm_ignore_msrs = "N";
    poor.hugepages_2m_total = 0;
    CHECK(compute_jitter_score(poor) < 55);
    CHECK_EQ(latency_grade(compute_jitter_score(poor)), std::string("D"));
}

static void test_cache_and_capture() {
    // Direct capture without a shell: first line only, exit code preserved.
    int rc = -1;
    std::string out = run_capture_line({"/bin/sh", "-c", "printf 'first line\\nsecond line\\n'"}, &rc);
    CHECK_EQ(rc, 0);
    CHECK_EQ(out, std::string("first line"));
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "printf 'ready\\n'; sleep 0.02; printf '%070000d' 1; exit 9"}, &rc),
             std::string("ready"));
    CHECK_EQ(rc, 9);
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "printf '%070000d' 1"}, &rc), std::string(65536, '0'));
    CHECK_EQ(rc, 0);
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "printf 'no-newline'"}, &rc), std::string("no-newline"));
    CHECK_EQ(rc, 0);
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "echo oops >&2; exit 7"}, &rc), std::string(""));
    CHECK_EQ(rc, 7);
    CHECK_EQ(run_capture_line({"/definitely/not/a/command"}, &rc), std::string(""));
    CHECK_EQ(rc, 127);
    auto t0 = std::chrono::steady_clock::now();
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "sleep 5"}, &rc, 120), std::string(""));
    CHECK_EQ(rc, 124);
    CHECK_EQ(run_capture_line({"/bin/sh", "-c", "printf 'early\\n'; exec 1>&-; exec sleep 3"}, &rc, 120), std::string(""));
    CHECK_EQ(rc, 124);
    auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(
                       std::chrono::steady_clock::now() - t0).count();
    CHECK(elapsed < 2000);

    // Fingerprint validation and persistent cache roundtrip.
    std::string dir = make_tmpdir();
    std::string cache = dir + "/version-cache-test.json";
    ::unlink(cache.c_str());
    ::unsetenv("HAYATE_NO_PROBE_CACHE");
    FileFingerprint fp;
    CHECK(file_fingerprint("/bin/echo", fp));
    CHECK(fp.size > 0 && fp.inode != 0);
    CHECK(!file_fingerprint("/definitely/not/a/file", fp));
    FileFingerprint good;
    CHECK(file_fingerprint("/bin/echo", good));
    std::string cached;
    CHECK(!read_cached_version(cache, "/bin/echo", good, cached));
    CHECK(write_cached_version(cache, "/bin/echo", good, "echo 1.0"));
    CHECK(read_cached_version(cache, "/bin/echo", good, cached));
    CHECK_EQ(cached, std::string("echo 1.0"));
    FileFingerprint stale = good;
    stale.size += 1;
    CHECK(!read_cached_version(cache, "/bin/echo", stale, cached));
    CHECK(!read_cached_version(cache, "/bin/cat", good, cached));
    ::write_file_atomic(cache, "{broken json");
    CHECK(!read_cached_version(cache, "/bin/echo", good, cached));

    // Full cached_command_line: miss runs command, hit bypasses execution
    // even when the requested arguments change.
    ::unlink(cache.c_str());
    CHECK_EQ(cached_command_line("/bin/echo", {"hello"}, cache), std::string("hello"));
    CHECK_EQ(cached_command_line("/bin/echo", {"ignored-on-hit"}, cache), std::string("hello"));
    // Disabling the cache forces a fresh execution.
    ::setenv("HAYATE_NO_PROBE_CACHE", "1", 1);
    CHECK_EQ(cached_command_line("/bin/echo", {"fresh"}, cache), std::string("fresh"));
    ::unsetenv("HAYATE_NO_PROBE_CACHE");
    // Failing commands are not cached; result is empty.
    CHECK_EQ(cached_command_line("/bin/sh", {"-c", "exit 3"}, cache + ".fail"), std::string(""));
    CHECK(!path_exists(cache + ".fail"));
    ::unlink(cache.c_str());
}

int main() {
    test_json();
    test_cpu_list();
    test_probe();
    test_storage();
    test_resource_limits();
    test_cache_and_capture();
    test_planner();
    test_qmp_full();
    test_memopt();
    test_scheduler();
    std::filesystem::remove_all(make_tmpdir());
    if (g_failures) {
        std::fprintf(stderr, "%d test(s) failed\n", g_failures);
        return 1;
    }
    std::printf("all engine tests passed\n");
    return 0;
}
