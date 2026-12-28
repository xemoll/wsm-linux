#include "cache.hpp"
#include "probe.hpp"

#include "util.hpp"

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <fcntl.h>
#include <linux/btrfs.h>
#include <linux/magic.h>
#include <cstring>
#include <fstream>
#include <map>
#include <sched.h>
#include <set>
#include <sstream>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <sys/statvfs.h>
#include <sys/sysmacros.h>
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
                if (f == "avx") h.has_avx = true;
                else if (f == "avx2") h.has_avx2 = true;
                else if (f == "ssse3") h.has_ssse3 = true;
                else if (f == "popcnt") h.has_popcnt = true;
                else if (f == "xsave") h.has_xsave = true;
                else if (f == "xsaveopt") h.has_xsaveopt = true;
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
        else if (key == "HugePages_Rsvd") h.hugepages_reserved = value;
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
    probe_drm(h, "/sys/class/drm");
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

std::string block_kind(const std::string& device, const std::string& root, int depth) {
    if (device.empty() || depth >= 8) return "unknown";
    const auto base = root + "/" + device;
    if (path_exists(base + "/partition")) {
        return block_kind(basename_of(dirname_of(read_symlink(base))), root, depth + 1);
    }
    auto children = list_dir(base + "/slaves");
    if (!children.empty()) {
        std::string kind = "nvme";
        for (const auto& child : children) {
            auto leaf = block_kind(child, root, depth + 1);
            if (leaf == "hdd") return "hdd";
            if (leaf == "unknown" || (leaf == "ssd" && kind == "nvme")) kind = leaf;
        }
        return kind;
    }
    if (device.starts_with("loop") || device.starts_with("zram") || device.starts_with("dm-") ||
        device.starts_with("ram") || device.starts_with("md")) return "unknown";
    const auto rotational = read_trimmed(base + "/queue/rotational");
    if (rotational == "1") return "hdd";
    if (rotational != "0") return "unknown";
    return device.starts_with("nvme") ? "nvme" : "ssd";
}

static std::string btrfs_device(const std::string& path) {
    int fd = ::open(path.c_str(), O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) return {};
    btrfs_ioctl_fs_info_args info{};
    int result = ::ioctl(fd, BTRFS_IOC_FS_INFO, &info);
    ::close(fd);
    if (result != 0 || info.num_devices != 1) return {};
    std::string uuid;
    for (size_t index = 0; index < sizeof(info.fsid); ++index) {
        if (index == 4 || index == 6 || index == 8 || index == 10) uuid += '-';
        uuid += hex_str(info.fsid[index], 2);
    }
    const auto devices = list_dir("/sys/fs/btrfs/" + uuid + "/devices");
    return devices.size() == 1 ? devices.front() : std::string{};
}

Storage probe_storage(const std::string& path) {
    Storage disk;
    struct stat file{};
    struct statfs volume{};
    if (::stat(path.c_str(), &file) != 0 || (!S_ISREG(file.st_mode) && !S_ISDIR(file.st_mode)) ||
        ::statfs(path.c_str(), &volume) != 0) return disk;
    disk.total_bytes = volume.f_blocks * volume.f_bsize;
    disk.available_bytes = volume.f_bavail * volume.f_bsize;
    disk.read_only = (volume.f_flags & ST_RDONLY) != 0;
    if (volume.f_type == TMPFS_MAGIC) {
        disk.kind = "tmpfs";
        return disk;
    }
    if (volume.f_type == BTRFS_SUPER_MAGIC) {
        disk.device = btrfs_device(path);
    } else if (major(file.st_dev) != 0) {
        disk.device = basename_of(read_symlink(fmt("/sys/dev/block/%u:%u", major(file.st_dev), minor(file.st_dev))));
    }
    disk.kind = block_kind(disk.device);
    return disk;
}

void Storage::write_json(JsonWriter& writer) const {
    writer.begin_object();
    writer.kv("kind", kind).kv("device", device).kv("read_only", read_only);
    writer.kv("total_bytes", total_bytes).kv("available_bytes", available_bytes).end_object();
}

std::string disk_error(const std::string& path, const Storage& storage) {
    struct stat file{};
    if (path.empty()) return "macOS disk image path is required";
    if (::stat(path.c_str(), &file) != 0) return "macOS disk image unavailable: " + path + ": " + std::strerror(errno);
    if (!S_ISREG(file.st_mode)) return "expected a regular disk image: " + path;
    if (storage.read_only) return "VM disk is on a read-only filesystem: " + path;
    if (::access(path.c_str(), R_OK | W_OK) != 0) return "VM disk requires read and write access: " + path;
    if (storage.total_bytes && storage.available_bytes < (64ULL << 20)) {
        return "less than 64 MiB free on the VM disk filesystem; free space before starting";
    }
    return {};
}

bool qemu_uring_available(const std::string& binary) {
    std::string system_qemu;
    if (!find_in_path("qemu-system-x86_64", system_qemu) ||
        (binary != system_qemu && binary != "qemu-system-x86_64")) return false;
    int status = -1;
    run_capture_line({binary, "-nodefaults", "-machine", "none", "-display", "none", "-S", "-blockdev",
                      "driver=file,node-name=probe,filename=/proc/self/exe,aio=io_uring,read-only=on,locking=off",
                      "-dump-vmstate", "/dev/null"}, &status, 1500);
    return status == 0;
}

void probe_drm(Host& host, const std::string& root) {
    for (const auto& name : list_dir(root)) {
        if (!name.starts_with("card") || name.size() == 4 || name.find_first_not_of("0123456789", 4) != std::string::npos) continue;
        const auto id = read_trimmed(root + "/" + name + "/device/vendor");
        const std::string vendor = id == "0x10de" ? "NVIDIA" : id == "0x1002" ? "AMD" : id == "0x8086" ? "Intel" : "unknown";
        const auto known = std::find(host.gpu_vendors.begin(), host.gpu_vendors.end(), vendor);
        if (host.drm_card.empty() || (vendor == "NVIDIA" && known == host.gpu_vendors.end())) host.drm_card = name;
        if (vendor == "NVIDIA") host.nvidia_gpu = true;
        if (known == host.gpu_vendors.end()) host.gpu_vendors.push_back(vendor);
    }
}

int Host::recommended_vcpus() const {
    const int count = static_cast<int>(cores.size());
    const int reserve = count >= 8 ? 2 : count >= 4 ? 1 : 0;
    int guest = count - reserve;
    if (cpu_quota > 0) guest = std::min(guest, cpu_quota);
    if (cpu_pressure >= 20 && guest >= 4) --guest;
    return std::max(1, guest);
}

uint64_t Host::reserve_mib() const {
    const uint64_t target = std::clamp<uint64_t>(mem_total_kib / (8 * 1024 * 256) * 256, min_reserve_mib, 4096);
    return target + (memory_pressure >= 1 ? 1024 : 0);
}

uint64_t Host::auto_available_mib() const {
    return std::min({mem_total_kib, mem_available_kib, high_available_kib}) / 1024;
}

void apply_cgroup_limits(Host& host, const std::string& root, std::string group) {
    if (!group.starts_with('/') || group.ends_with("/..") || group.find("/../") != std::string::npos) return;
    for (;;) {
        const auto path = root + (group == "/" ? "" : group);
        int64_t quota = 0, period = 0;
        if (std::ifstream(path + "/cpu.max") >> quota >> period && quota > 0 && period > 0) {
            const int cpus = static_cast<int>(std::clamp<int64_t>(quota / period, 1, CPU_SETSIZE));
            if (!host.cpu_quota || cpus < host.cpu_quota) host.cpu_quota = cpus;
        }
        int64_t maximum = 0, high = 0, current = 0;
        const bool limited = std::ifstream(path + "/memory.max") >> maximum && maximum >= 0;
        const bool throttled = std::ifstream(path + "/memory.high") >> high && high >= 0;
        if ((limited || throttled) && std::ifstream(path + "/memory.current") >> current && current >= 0) {
            if (limited) {
                host.mem_total_kib = std::min<uint64_t>(host.mem_total_kib, maximum / 1024);
                host.mem_available_kib = std::min<uint64_t>(host.mem_available_kib, std::max<int64_t>(0, maximum - current) / 1024);
            }
            if (throttled) host.high_available_kib = std::min<uint64_t>(host.high_available_kib, std::max<int64_t>(0, high - current) / 1024);
        }
        if (host.hugepages_available_mib() && std::ifstream(path + "/hugetlb.2MB.max") >> maximum && maximum >= 0 &&
            std::ifstream(path + "/hugetlb.2MB.current") >> current && current >= 0) {
            host.hugepage_limit_mib = std::min<uint64_t>(host.hugepage_limit_mib, std::max<int64_t>(0, maximum - current) >> 20);
        }
        if (group == "/") break;
        group = dirname_of(group);
    }
}

static double pressure(const char* resource) {
    const auto line = read_file(std::string("/proc/pressure/") + resource);
    double average = 0;
    if (std::sscanf(line.c_str(), "some avg10=%lf", &average) != 1) return 0;
    return average;
}

void read_resources(Host& host) {
    parse_meminfo(host);
    struct statfs volume{};
    host.hugepages_writable = ::statfs("/dev/hugepages", &volume) == 0 && volume.f_type == HUGETLBFS_MAGIC &&
                              volume.f_bsize == (2 << 20) && ::access("/dev/hugepages", R_OK | W_OK | X_OK) == 0;
    for (const auto& line : split(read_file("/proc/self/cgroup"), '\n')) {
        if (line.starts_with("0::")) apply_cgroup_limits(host, "/sys/fs/cgroup", line.substr(3));
    }
    host.cpu_pressure = pressure("cpu");
    host.memory_pressure = pressure("memory");
    host.io_pressure = pressure("io");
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
    if (scope != ProbeScope::Scheduling && !full_ready) {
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
    read_resources(h);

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
    if (scope == ProbeScope::Full && home && *home) h.home = probe_storage(home);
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
    w.kv("quota_cpus", h.cpu_quota).kv("recommended_vcpus", h.recommended_vcpus());
    w.key("flags").begin_object();
    w.kv("avx2", h.has_avx2).kv("svm", h.has_svm).kv("vmx", h.has_vmx);
    w.kv("avx", h.has_avx).kv("xsave", h.has_xsave).kv("xsaveopt", h.has_xsaveopt);
    w.kv("ssse3", h.has_ssse3).kv("popcnt", h.has_popcnt);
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
    w.kv("reserve_mib", h.reserve_mib()).kv("auto_available_mib", h.auto_available_mib());
    w.end_object();
    w.key("pressure").begin_object();
    w.kv("cpu_avg10", h.cpu_pressure).kv("memory_avg10", h.memory_pressure).kv("io_avg10", h.io_pressure);
    w.end_object();

    w.key("hugepages").begin_object();
    w.kv("size_kib", h.hugepage_size_kib).kv("total", h.hugepages_total).kv("free", h.hugepages_free);
    w.kv("available_mib", h.hugepages_available_mib());
    w.kv("reserved", h.hugepages_reserved).kv("writable", h.hugepages_writable);
    w.kv("total_1g", h.hugepages_1g_total).kv("free_1g", h.hugepages_1g_free);
    w.end_object();

    w.key("kvm").begin_object();
    w.kv("device", h.kvm_device).kv("loaded", h.kvm_loaded).kv("nested", h.kvm_nested);
    w.kv("ignore_msrs", h.kvm_ignore_msrs).kv("report_ignored_msrs", h.kvm_report_ignored_msrs)
     .kv("iommu_groups", h.iommu_groups);
    w.end_object();

    w.key("gpu").begin_object();
    w.kv("nvidia", h.nvidia_gpu).kv("driver", h.nvidia_driver).kv("drm_card", h.drm_card);
    w.key("vendors").begin_array();
    for (const auto& vendor : h.gpu_vendors) w.string(vendor);
    w.end_array();
    w.end_object();

    w.key("audio").begin_object();
    w.kv("present", h.has_audio).kv("hint", h.audio_hint);
    w.end_object();

    w.key("disk").begin_object();
    w.kv("home_total_bytes", h.home.total_bytes).kv("home_avail_bytes", h.home.available_bytes);
    w.kv("rotational", h.home.kind == "hdd").kv("device", h.home.device).kv("kind", h.home.kind);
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
