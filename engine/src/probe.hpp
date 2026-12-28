#pragma once
#include "json.hpp"
#include <algorithm>
#include <cstdint>
#include <map>
#include <string>
#include <vector>

namespace hayate {

struct PhysicalCore {
    int pkg_id = -1;
    int core_id = -1;
    std::vector<int> threads;
    int primary() const { return threads.empty() ? -1 : threads.front(); }
};

struct Storage {
    std::string kind = "unknown";
    std::string device;
    uint64_t total_bytes = 0;
    uint64_t available_bytes = 0;
    bool read_only = false;

    bool solid_state() const { return kind == "ssd" || kind == "nvme"; }
    void write_json(JsonWriter& writer) const;
};

Storage probe_storage(const std::string& path);
std::string disk_error(const std::string& path, const Storage& storage);
std::string block_kind(const std::string& device, const std::string& root = "/sys/class/block", int depth = 0);
bool qemu_uring_available(const std::string& binary);

struct Host {
    std::string os_pretty, kernel, arch, cpu_model, cpu_vendor;
    int logical_cpus = 0;
    int cpu_quota = 0;
    double cpu_pressure = 0;
    double memory_pressure = 0;
    double io_pressure = 0;
    std::vector<PhysicalCore> cores;
    int threads_per_core = 1;
    int package_count = 0;

    uint64_t mem_total_kib = 0;
    uint64_t mem_available_kib = 0;
    uint64_t high_available_kib = UINT64_MAX;
    uint64_t swap_total_kib = 0;
    uint64_t swap_free_kib = 0;
    uint64_t hugepage_size_kib = 0;
    uint64_t hugepages_total = 0;
    uint64_t hugepages_free = 0;
    uint64_t hugepages_reserved = 0;
    uint64_t hugepage_limit_mib = UINT64_MAX;
    bool hugepages_writable = false;
    uint64_t hugepages_1g_total = 0;
    uint64_t hugepages_1g_free = 0;

    bool kvm_device = false;
    bool kvm_loaded = false;
    bool kvm_nested = false;
    std::string kvm_ignore_msrs;
    std::string kvm_report_ignored_msrs;
    int iommu_groups = 0;

    bool nvidia_gpu = false;
    std::string nvidia_driver;
    std::string drm_card;
    std::vector<std::string> gpu_vendors;

    bool has_avx = false;
    bool has_avx2 = false;
    bool has_ssse3 = false;
    bool has_popcnt = false;
    bool has_xsave = false;
    bool has_xsaveopt = false;
    bool has_svm = false;
    bool has_vmx = false;
    bool has_sse4_2 = false;
    bool has_aes = false;
    bool has_fma = false;
    bool has_bmi1 = false;
    bool has_bmi2 = false;
    bool has_f16c = false;
    bool has_movbe = false;
    bool has_nonstop_tsc = false;
    bool has_avic = false;
    bool has_npt = false;
    bool has_pcid = false;

    Storage home;

    bool has_audio = false;
    std::string audio_hint;

    std::map<std::string, bool> tools;
    std::string qemu_path;
    std::string qemu_version;
    std::string qemu_img_path;

    int64_t probed_at = 0;

    int recommended_vcpus() const;
    static constexpr uint64_t min_reserve_mib = 2048;
    uint64_t reserve_mib() const;
    uint64_t auto_available_mib() const;

    uint64_t hugepages_available_mib() const {
        if (!hugepages_writable || hugepage_size_kib != 2048 || hugepages_free <= hugepages_reserved) return 0;
        return std::min(hugepage_limit_mib, (hugepages_free - hugepages_reserved) * 2);
    }
    int memory_available_mib() const { return static_cast<int>(mem_available_kib / 1024); }
    int memory_total_mib() const { return static_cast<int>(mem_total_kib / 1024); }
};

enum class ProbeScope { Full, Scheduling, Planning };
void apply_cgroup_limits(Host& host, const std::string& root, std::string group);
void read_resources(Host& host);
void probe_drm(Host& host, const std::string& root);
Host probe_host(ProbeScope scope = ProbeScope::Full);
std::string host_to_json(const Host& h);
void host_write_json(JsonWriter& w, const Host& h);

} // namespace hayate
