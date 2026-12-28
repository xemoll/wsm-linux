#include "cache.hpp"
#include "probe.hpp"

#include "util.hpp"

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <climits>
#include <cstring>
#include <fstream>
#include <map>
#include <sched.h>
#include <set>
#include <sstream>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/utsname.h>
#include <unistd.h>

namespace hayate {

namespace {

std::string unquote(std::string s) {
    if (s.size() >= 2 && s.front() == '"' && s.back() == '"') return s.substr(1, s.size() - 2);
    return s;
}

std::string parse_os_release() {
    std::string content = read_file("/etc/os-release");
    for (auto& line : split(content, '\n')) {
        auto eq = line.find('=');
        if (eq == std::string::npos) continue;
        if (line.substr(0, eq) == "PRETTY_NAME") return unquote(line.substr(eq + 1));
    }
    return "Linux";
}

void parse_cpuinfo(Host& h) {
    bool got_model = false, got_vendor = false, got_flags = false;
    std::ifstream in("/proc/cpuinfo");
    std::string line;
    while (std::getline(in, line)) {
        auto colon = line.find(':');
        if (colon == std::string::npos) continue;
        std::string key = trim(line.substr(0, colon));
        std::string val = trim(line.substr(colon + 1));
        if (key == "model name" && !got_model) { h.cpu_model = val; got_model = true; }
        else if (key == "vendor_id" && !got_vendor) { h.cpu_vendor = val; got_vendor = true; }
        else if (key == "flags" && !got_flags) {
            got_flags = true;
            std::istringstream fs(val);
            std::string f;
            while (fs >> f) {
                if (f == "avx2") h.has_avx2 = true;
                else if (f == "svm") h.has_svm = true;
                else if (f == "vmx") h.has_vmx = true;
                else if (f == "sse4_2") h.has_sse4_2 = true;
                else if (f == "aes") h.has_aes = true;
                else if (f == "fma") h.has_fma = true;
                else if (f == "bmi1") h.has_bmi1 = true;
                else if (f == "bmi2") h.has_bmi2 = true;
                else if (f == "f16c") h.has_f16c = true;
                else if (f == "movbe") h.has_movbe = true;
                else if (f == "nonstop_tsc") h.has_nonstop_tsc = true;
                else if (f == "avic") h.has_avic = true;
                else if (f == "npt") h.has_npt = true;
                else if (f == "pcid") h.has_pcid = true;
            }
        }
        if (got_model && got_vendor && got_flags) break;
    }
}

void parse_meminfo(Host& h) {
    std::string content = read_file("/proc/meminfo");
    for (auto& line : split(content, '\n')) {
        auto colon = line.find(':');
        if (colon == std::string::npos) continue;
        std::string key = line.substr(0, colon);
        std::istringstream vs(line.substr(colon + 1));
        uint64_t value = 0;
        vs >> value;
        if (key == "MemTotal") h.mem_total_kib = value;
        else if (key == "MemAvailable") h.mem_available_kib = value;
        else if (key == "SwapTotal") h.swap_total_kib = value;
        else if (key == "SwapFree") h.swap_free_kib = value;
        else if (key == "HugePages_Total") h.hugepages_total = value;
        else if (key == "HugePages_Free") h.hugepages_free = value;
        else if (key == "Hugepagesize") h.hugepage_size_kib = value;
    }
}

void parse_topology(Host& h) {
    std::vector<int> online;
    cpu_set_t allowed;
    if (::sched_getaffinity(0, sizeof(allowed), &allowed) == 0) {
        for (int cpu = 0; cpu < CPU_SETSIZE; ++cpu) {
            if (CPU_ISSET(cpu, &allowed)) online.push_back(cpu);
        }
    }
    if (online.empty()) {
        std::string s = read_file("/sys/devices/system/cpu/online");
        if (!s.empty()) online = parse_cpu_list(s);
    }
    if (online.empty()) {
        for (auto& name : list_dir("/sys/devices/system/cpu")) {
            if (name.size() > 3 && name.rfind("cpu", 0) == 0) {
                bool digits = true;
                for (size_t i = 3; i < name.size(); ++i)
                    if (!std::isdigit(static_cast<unsigned char>(name[i]))) { digits = false; break; }
                if (digits) online.push_back(std::atoi(name.c_str() + 3));
            }
        }
    }
    std::sort(online.begin(), online.end());
    online.erase(std::unique(online.begin(), online.end()), online.end());
    h.logical_cpus = static_cast<int>(online.size());

    struct Key {
        int pkg, core;
        bool operator<(const Key& o) const { return pkg != o.pkg ? pkg < o.pkg : core < o.core; }
    };
    std::map<Key, std::vector<int>> groups;
    bool topology_ok = true;
    for (int cpu : online) {
        std::string base = "/sys/devices/system/cpu/cpu" + std::to_string(cpu) + "/topology/";
        std::string core_s = read_file(base + "core_id");
        std::string pkg_s = read_file(base + "physical_package_id");
        if (core_s.empty() || pkg_s.empty()) { topology_ok = false; break; }
        int core_id = std::atoi(core_s.c_str());
        int pkg_id = std::atoi(pkg_s.c_str());
        groups[{pkg_id, core_id}].push_back(cpu);
    }

    if (topology_ok && !groups.empty() && groups.size() >= static_cast<size_t>(online.size()) / 64) {
        std::set<int> pkgs;
        for (auto& [k, threads] : groups) {
            std::sort(threads.begin(), threads.end());
            PhysicalCore c;
            c.pkg_id = k.pkg;
            c.core_id = k.core;
            c.threads = threads;
            h.cores.push_back(std::move(c));
            pkgs.insert(k.pkg);
        }
        std::sort(h.cores.begin(), h.cores.end(), [](const PhysicalCore& a, const PhysicalCore& b) {
            return a.threads.front() < b.threads.front();
        });
        h.package_count = static_cast<int>(pkgs.size());
        h.threads_per_core = 1;
        for (auto& c : h.cores) h.threads_per_core = std::max(h.threads_per_core, static_cast<int>(c.threads.size()));
    } else {
        // Unknown topology: expose every logical CPU as an independent core.
        h.cores.clear();
        for (int cpu : online) {
            PhysicalCore c;
            c.threads = {cpu};
            h.cores.push_back(std::move(c));
        }
        h.package_count = 1;
        h.threads_per_core = 1;
    }
}

std::string read_trimmed(const std::string& path) { return trim(read_file(path)); }

void probe_gpu(Host& h) {
    std::string ver = read_file("/proc/driver/nvidia/version");
    if (!ver.empty()) {
        h.nvidia_gpu = true;
        h.nvidia_driver = trim(split(ver, '\n').front());
    }
    for (auto& name : list_dir("/sys/class/drm")) {
        if (name.rfind("card", 0) != 0 || name.find('-') != std::string::npos) continue;
        std::string vendor = trim(read_file("/sys/class/drm/" + name + "/device/vendor"));
        if (vendor == "0x10de") {
            h.nvidia_gpu = true;
            if (h.drm_card.empty()) h.drm_card = name;
        }
    }
}

void probe_audio(Host& h) {
    const char* xdg = std::getenv("XDG_RUNTIME_DIR");
    if (xdg) {
        std::string base(xdg);
        if (path_exists(base + "/pipewire-0")) { h.has_audio = true; h.audio_hint = "pipewire"; return; }
        if (path_exists(base + "/pulse/native")) { h.has_audio = true; h.audio_hint = "pulse"; return; }
    }
    if (dir_exists("/dev/snd")) { h.has_audio = true; h.audio_hint = "/dev/snd"; return; }
}

void probe_tools(Host& h) {
    const char* names[] = {"qemu-system-x86_64", "qemu-img", "dmg2img", "ssh", "scp", "curl",
                           "ssh-keygen", "7z", "mkfs.fat", "mcopy", "podman", "docker"};
    for (const char* n : names) {
        std::string p;
        bool ok = find_in_path(n, p);
        h.tools[n] = ok;
        if (std::string(n) == "qemu-system-x86_64" && ok) h.qemu_path = p;
        if (std::string(n) == "qemu-img" && ok) h.qemu_img_path = p;
    }
    if (!h.qemu_path.empty()) {
        h.qemu_version = probe_qemu_version(h.qemu_path);
    }
}

} // namespace

// Detect whether the filesystem holding HOME lives on a rotational disk.
// Resolves the mount source from /proc/self/mountinfo through /dev symlinks
// (e.g. /dev/mapper/root -> dm-0) and inspects the block queue attribute.
void probe_home_disk(Host& h) {
    const char* home = std::getenv("HOME");
    if (!home || !*home) return;
    const std::string home_path = home;
    std::string content = read_file("/proc/self/mountinfo");
    std::string best_mount, best_source;
    for (const auto& line : split(content, '\n')) {
        auto sep = line.find(" - ");
        if (sep == std::string::npos) continue;
        auto before = split(line.substr(0, sep), ' ');
        if (before.size() < 5) continue;
        const std::string& mount = before[4];
        bool match = home_path == mount ||
                     (home_path.size() > mount.size() && home_path.compare(0, mount.size(), mount) == 0 &&
                      (mount == "/" || home_path[mount.size()] == '/'));
        if (!match || mount.size() < best_mount.size()) continue;
        auto after = split(line.substr(sep + 3), ' ');
        if (after.size() < 2) continue;
        best_mount = mount;
        best_source = after[1];
    }
    if (best_source.rfind("/dev/", 0) != 0) return;
    char resolved[PATH_MAX];
    std::string device_path = best_source;
    if (::realpath(best_source.c_str(), resolved)) device_path = resolved;
    std::string name = device_path;
    auto slash = name.rfind('/');
    if (slash != std::string::npos) name = name.substr(slash + 1);
    h.disk_device = name;
    std::string rot = trim(read_file("/sys/class/block/" + name + "/queue/rotational"));
    if (rot == "1") h.disk_rotational = true;
}

Host probe_host(ProbeScope scope) {
    static bool cpu_ready = false;
    static bool full_ready = false;
    static Host cached_static;
    if (!cpu_ready) {
        struct utsname u {};
        if (::uname(&u) == 0) {
            cached_static.kernel = u.release;
            cached_static.arch = u.machine;
        }
        parse_cpuinfo(cached_static);
        parse_topology(cached_static);
        cpu_ready = true;
    }
    if (scope == ProbeScope::Full && !full_ready) {
        cached_static.os_pretty = parse_os_release();
        for (auto& name : list_dir("/sys/kernel/iommu_groups")) {
            if (!name.empty() && std::isdigit(static_cast<unsigned char>(name[0]))) {
                ++cached_static.iommu_groups;
            }
        }
        probe_gpu(cached_static);
        probe_tools(cached_static);
        full_ready = true;
    }

    Host h = cached_static;
    h.probed_at = unix_time_now();
    parse_meminfo(h);

    h.kvm_device = ::access("/dev/kvm", R_OK | W_OK) == 0;
    h.kvm_ignore_msrs = read_trimmed("/sys/module/kvm/parameters/ignore_msrs");
    h.kvm_report_ignored_msrs = read_trimmed("/sys/module/kvm/parameters/report_ignored_msrs");
    if (scope == ProbeScope::Scheduling) return h;
    h.kvm_loaded = dir_exists("/sys/module/kvm");
    h.kvm_nested = read_trimmed("/sys/module/kvm/parameters/nested") == "Y";

    {
        std::string hp1g_total = read_trimmed("/sys/kernel/mm/hugepages/hugepages-1048576kB/nr_hugepages");
        std::string hp1g_free = read_trimmed("/sys/kernel/mm/hugepages/hugepages-1048576kB/free_hugepages");
        if (!hp1g_total.empty()) h.hugepages_1g_total = std::strtoull(hp1g_total.c_str(), nullptr, 10);
        if (!hp1g_free.empty()) h.hugepages_1g_free = std::strtoull(hp1g_free.c_str(), nullptr, 10);
    }

    probe_audio(h);

    const char* home = std::getenv("HOME");
    struct statvfs sv {};
    if (home && ::statvfs(home, &sv) == 0) {
        h.home_total_bytes = static_cast<uint64_t>(sv.f_blocks) * sv.f_frsize;
        h.home_avail_bytes = static_cast<uint64_t>(sv.f_bavail) * sv.f_frsize;
    }
    probe_home_disk(h);
    return h;
}

void host_write_json(JsonWriter& w, const Host& h) {
    w.begin_object();
    w.kv("os", h.os_pretty);
    w.kv("kernel", h.kernel);
    w.kv("arch", h.arch);
    w.kv("cpu_model", h.cpu_model);
    w.kv("cpu_vendor", h.cpu_vendor);
    w.key("cpu").begin_object();
    w.kv("logical", h.logical_cpus);
    w.kv("cores", static_cast<int>(h.cores.size()));
    w.kv("threads_per_core", h.threads_per_core);
    w.kv("packages", h.package_count);
    w.key("flags").begin_object();
    w.kv("avx2", h.has_avx2).kv("svm", h.has_svm).kv("vmx", h.has_vmx);
    w.kv("sse4_2", h.has_sse4_2).kv("aes", h.has_aes);
    w.kv("fma", h.has_fma).kv("bmi1", h.has_bmi1).kv("bmi2", h.has_bmi2);
    w.kv("f16c", h.has_f16c).kv("movbe", h.has_movbe);
    w.kv("nonstop_tsc", h.has_nonstop_tsc).kv("avic", h.has_avic).kv("npt", h.has_npt)
     .kv("pcid", h.has_pcid);
    w.end_object();
    w.key("core_list").begin_array();
    for (auto& c : h.cores) {
        w.begin_object();
        w.kv("pkg", c.pkg_id).kv("core", c.core_id).key("threads").begin_array();
        for (int t : c.threads) w.number(t);
        w.end_array();
        w.end_object();
    }
    w.end_array();
    w.end_object();

    w.key("memory").begin_object();
    w.kv("total_kib", h.mem_total_kib).kv("available_kib", h.mem_available_kib);
    w.kv("swap_total_kib", h.swap_total_kib).kv("swap_free_kib", h.swap_free_kib);
    w.kv("total_mib", h.memory_total_mib()).kv("available_mib", h.memory_available_mib());
    w.end_object();

    w.key("hugepages").begin_object();
    w.kv("size_kib", h.hugepage_size_kib).kv("total", h.hugepages_total).kv("free", h.hugepages_free);
    w.kv("available_mib", h.hugepages_available_mib());
    w.kv("total_1g", h.hugepages_1g_total).kv("free_1g", h.hugepages_1g_free);
    w.end_object();

    w.key("kvm").begin_object();
    w.kv("device", h.kvm_device).kv("loaded", h.kvm_loaded).kv("nested", h.kvm_nested);
    w.kv("ignore_msrs", h.kvm_ignore_msrs).kv("report_ignored_msrs", h.kvm_report_ignored_msrs)
     .kv("iommu_groups", h.iommu_groups);
    w.end_object();

    w.key("gpu").begin_object();
    w.kv("nvidia", h.nvidia_gpu).kv("driver", h.nvidia_driver).kv("drm_card", h.drm_card);
    w.end_object();

    w.key("audio").begin_object();
    w.kv("present", h.has_audio).kv("hint", h.audio_hint);
    w.end_object();

    w.key("disk").begin_object();
    w.kv("home_total_bytes", h.home_total_bytes).kv("home_avail_bytes", h.home_avail_bytes);
    w.kv("rotational", h.disk_rotational).kv("device", h.disk_device);
    w.end_object();

    w.key("tools").begin_object();
    for (auto& [name, ok] : h.tools) w.kv(name, ok);
    w.end_object();
    w.kv("qemu_path", h.qemu_path);
    w.kv("qemu_version", h.qemu_version);
    w.kv("qemu_img_path", h.qemu_img_path);
    w.kv("probed_at", h.probed_at);
    w.end_object();
}

std::string host_to_json(const Host& h) {
    JsonWriter w;
    host_write_json(w, h);
    return w.take();
}

} // namespace hayate
