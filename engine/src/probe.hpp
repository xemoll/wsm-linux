#pragma once
#include "json.hpp"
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

struct Host {
    std::string os_pretty, kernel, arch, cpu_model, cpu_vendor;
    int logical_cpus = 0;
    std::vector<PhysicalCore> cores;
    int threads_per_core = 1;
    int package_count = 0;

    uint64_t mem_total_kib = 0;
    uint64_t mem_available_kib = 0;
    uint64_t swap_total_kib = 0;
    uint64_t swap_free_kib = 0;
    uint64_t hugepage_size_kib = 0;
    uint64_t hugepages_total = 0;
    uint64_t hugepages_free = 0;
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

    bool has_avx2 = false;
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

    uint64_t home_total_bytes = 0;
    uint64_t home_avail_bytes = 0;
    bool disk_rotational = false;
    std::string disk_device;

    bool has_audio = false;
    std::string audio_hint;

    std::map<std::string, bool> tools;
    std::string qemu_path;
    std::string qemu_version;
    std::string qemu_img_path;

    int64_t probed_at = 0;

    int recommended_vcpus() const {
        const int count = static_cast<int>(cores.size());
        if (count >= 8) return count - 2;
        if (count >= 4) return count - 1;
        return count > 0 ? count : 1;
    }

    uint64_t hugepages_available_mib() const {
        if (hugepage_size_kib == 0) return 0;
        return hugepages_free * hugepage_size_kib / 1024;
    }
    int memory_available_mib() const { return static_cast<int>(mem_available_kib / 1024); }
    int memory_total_mib() const { return static_cast<int>(mem_total_kib / 1024); }
};

enum class ProbeScope { Full, Scheduling };
Host probe_host(ProbeScope scope = ProbeScope::Full);
std::string host_to_json(const Host& h);
void host_write_json(JsonWriter& w, const Host& h);

} // namespace hayate
