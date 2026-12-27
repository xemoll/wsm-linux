#pragma once

#include <cstdint>
#include <string>
#include <vector>

namespace hayate {

struct KsmInfo {
    bool supported = false;
    bool running = false;
    uint64_t pages_shared = 0;
    uint64_t pages_sharing = 0;
    uint64_t pages_unshared = 0;
    uint64_t pages_volatile = 0;
    uint64_t full_scans = 0;
    uint64_t pages_to_scan = 0;
    uint64_t sleep_millisecs = 0;
    uint64_t page_size_bytes = 4096;

    uint64_t saved_bytes() const { return pages_sharing * page_size_bytes; }
};

struct ZramDevice {
    std::string name;
    uint64_t orig_data_bytes = 0;
    uint64_t compr_data_bytes = 0;
    uint64_t mem_used_bytes = 0;
    std::string comp_algorithm;

    double ratio() const {
        if (compr_data_bytes == 0) return 0.0;
        return static_cast<double>(orig_data_bytes) / static_cast<double>(compr_data_bytes);
    }
};

struct ZswapInfo {
    bool supported = false;
    bool enabled = false;
    std::string compressor;
    uint64_t max_pool_percent = 0;
};

struct ThpInfo {
    std::string enabled;
    std::string defrag;
};

struct ProcessMemInfo {
    int pid = 0;
    bool found = false;
    std::string comm;
    uint64_t vm_size_kib = 0;
    uint64_t vm_rss_kib = 0;
    uint64_t vm_peak_kib = 0;
    uint64_t rss_anon_kib = 0;
    uint64_t rss_file_kib = 0;
    uint64_t rss_shmem_kib = 0;
    uint64_t vm_swap_kib = 0;
    uint64_t vm_pte_kib = 0;
    int threads = 0;
    uint64_t voluntary_ctxt_switches = 0;
    uint64_t nonvoluntary_ctxt_switches = 0;
};

struct MemOptReport {
    uint64_t mem_total_kib = 0;
    uint64_t mem_available_kib = 0;
    uint64_t mem_cached_kib = 0;
    uint64_t swap_total_kib = 0;
    uint64_t swap_free_kib = 0;
    uint64_t hugepages_2m_total = 0;
    uint64_t hugepages_2m_free = 0;
    uint64_t hugepages_1g_total = 0;
    uint64_t hugepages_1g_free = 0;
    KsmInfo ksm;
    std::vector<ZramDevice> zram;
    ZswapInfo zswap;
    ThpInfo thp;
    ProcessMemInfo process;
    std::vector<std::string> recommendations;
};

MemOptReport probe_memopt(int pid = 0);
std::string memopt_to_json(const MemOptReport& r);
int memopt_cli(int argc, char** argv);

} // namespace hayate
