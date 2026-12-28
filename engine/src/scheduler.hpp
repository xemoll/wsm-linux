#pragma once

#include <cstdint>
#include <string>
#include <vector>

namespace hayate {

struct Host;

struct CacheGroup {
    int level = 3;
    std::string size;
    std::vector<int> shared_cpus;
};

struct CpuFreqInfo {
    bool available = false;
    std::string driver;
    std::vector<std::string> governors;
    std::string current_governor;
    std::string epp; // energy_performance_preference (e.g. performance, balance_performance)
    uint64_t min_khz = 0;
    uint64_t max_khz = 0;
    uint64_t cur_khz = 0;
};

struct LatencyReport {
    std::string cpu_model;
    std::string cpu_vendor;
    int physical_cores = 0;
    int logical_cpus = 0;
    int threads_per_core = 1;
    std::vector<CacheGroup> l3_groups;
    bool unified_l3 = false;

    CpuFreqInfo cpufreq;
    std::string thp_enabled;
    std::string kvm_ignore_msrs;
    std::string kvm_report_ignored_msrs;
    bool kvm_device = false;
    bool has_nonstop_tsc = false;
    bool has_avic = false;
    bool has_npt = false;
    bool io_uring_ready = false;
    std::string kernel_version;

    uint64_t hugepages_2m_total = 0;
    uint64_t hugepages_2m_free = 0;
    uint64_t swap_total_kib = 0;
    uint64_t swap_used_kib = 0;
    int64_t sched_rt_runtime_us = 0;

    int jitter_score = 0; // 0..100 (higher = smoother, lower latency)
    std::string grade;    // A | B | C | D
    std::vector<int> recommended_vcpu_cpus;
    std::vector<int> recommended_host_cpus;
    std::vector<std::string> findings;
    std::vector<std::string> actions;
};

LatencyReport analyze_latency();
LatencyReport analyze_latency_with_host(const Host& h, bool check_io = true);
int compute_jitter_score(const LatencyReport& r);
std::string latency_grade(int score);
std::string latency_to_json(const LatencyReport& r);
int latency_cli(int argc, char** argv);
int rebalance_cli(int argc, char** argv);

} // namespace hayate
