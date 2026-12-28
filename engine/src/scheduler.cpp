#include "scheduler.hpp"

#include "json.hpp"
#include "probe.hpp"
#include "util.hpp"

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <sched.h>
#include <set>
#include <sstream>

namespace hayate {

namespace {

std::string read_trim(const std::string& path) {
    return trim(read_file(path));
}

uint64_t read_u64(const std::string& path) {
    std::string s = read_trim(path);
    if (s.empty()) return 0;
    return std::strtoull(s.c_str(), nullptr, 10);
}

std::string parse_bracketed(const std::string& raw) {
    auto lb = raw.find('[');
    auto rb = raw.find(']');
    if (lb != std::string::npos && rb != std::string::npos && rb > lb + 1) {
        return raw.substr(lb + 1, rb - lb - 1);
    }
    return trim(raw);
}

void probe_l3_topology(LatencyReport& r, const Host& h) {
    std::set<std::vector<int>> seen;
    for (const auto& c : h.cores) {
        int cpu = c.primary();
        if (cpu < 0) continue;
        std::string base = "/sys/devices/system/cpu/cpu" + std::to_string(cpu) + "/cache";
        for (const auto& entry : list_dir(base)) {
            if (entry.rfind("index", 0) != 0) continue;
            std::string dir = base + "/" + entry;
            int level = std::atoi(read_trim(dir + "/level").c_str());
            if (level != 3) continue;
            std::vector<int> shared = parse_cpu_list(read_trim(dir + "/shared_cpu_list"));
            std::sort(shared.begin(), shared.end());
            if (shared.empty() || !seen.insert(shared).second) continue;
            CacheGroup g;
            g.level = 3;
            g.size = read_trim(dir + "/size");
            g.shared_cpus = std::move(shared);
            r.l3_groups.push_back(std::move(g));
        }
    }
    r.unified_l3 = (r.l3_groups.size() == 1);
}

void probe_cpufreq(CpuFreqInfo& cf) {
    std::string base = "/sys/devices/system/cpu/cpu0/cpufreq";
    if (!dir_exists(base)) return;
    cf.available = true;
    cf.driver = read_trim(base + "/scaling_driver");
    cf.current_governor = read_trim(base + "/scaling_governor");
    cf.epp = read_trim(base + "/energy_performance_preference");
    cf.min_khz = read_u64(base + "/scaling_min_freq");
    cf.max_khz = read_u64(base + "/scaling_max_freq");
    cf.cur_khz = read_u64(base + "/scaling_cur_freq");
    std::istringstream iss(read_trim(base + "/scaling_available_governors"));
    std::string g;
    while (iss >> g) cf.governors.push_back(std::move(g));
}

void plan_core_split(LatencyReport& r, const Host& h) {
    const int phys = static_cast<int>(h.cores.size());
    const int guest_cores = h.recommended_vcpus();

    std::set<int> guest_set;
    for (int i = 0; i < guest_cores && i < phys; ++i) {
        int primary = h.cores[static_cast<size_t>(i)].primary();
        if (primary >= 0) {
            r.recommended_vcpu_cpus.push_back(primary);
            guest_set.insert(primary);
        }
    }
    for (const auto& c : h.cores) {
        for (int t : c.threads) {
            if (!guest_set.count(t)) r.recommended_host_cpus.push_back(t);
        }
    }
}

void build_advice(LatencyReport& r) {
    if (r.unified_l3) {
        r.findings.push_back("unified L3 cache across all cores (zero cross-CCX penalty)");
    } else if (r.l3_groups.size() > 1) {
        r.findings.push_back(std::to_string(r.l3_groups.size()) + " L3 cache domains detected (pin vCPUs inside one CCD/L3 for lower latency)");
    }
    if (r.has_nonstop_tsc) r.findings.push_back("nonstop_tsc present (safe +invtsc for macOS)");
    if (r.has_avic) r.findings.push_back("AMD AVIC supported (hardware virtual interrupt acceleration)");
    if (r.has_npt) r.findings.push_back("AMD NPT (Nested Page Tables) active");
    if (r.io_uring_ready) r.findings.push_back("system QEMU accepted an io_uring test device");

    if (!r.kvm_device) {
        r.actions.push_back("enable /dev/kvm access (usermod -aG kvm $USER and load kvm_amd/kvm_intel)");
    }
    if (r.cpu_vendor.find("AMD") != std::string::npos && r.kvm_ignore_msrs != "Y" && r.kvm_ignore_msrs != "1") {
        r.actions.push_back("check KVM ignore_msrs with wsm-linux tune before starting macOS on AMD");
    }
    if (r.cpufreq.available && r.cpufreq.current_governor != "performance") {
        r.actions.push_back("set CPU governor to 'performance' while running the VM to avoid frequency-scaling micro-stutters");
    }
    if (r.thp_enabled == "always") {
        r.actions.push_back("set THP to 'madvise' to reduce compaction latency spikes");
    }
    if (r.kvm_ignore_msrs == "Y" && r.kvm_report_ignored_msrs == "Y") {
        r.actions.push_back("set kvm.report_ignored_msrs=0 to avoid kernel log spam on AMD hosts");
    }
}

} // namespace

int compute_jitter_score(const LatencyReport& r) {
    int score = 100;
    if (!r.kvm_device) score -= 35;
    if (r.cpu_vendor.find("AMD") != std::string::npos && r.kvm_ignore_msrs != "Y" && r.kvm_ignore_msrs != "1") {
        score -= 20;
    }
    if (r.kvm_report_ignored_msrs == "Y" || r.kvm_report_ignored_msrs == "1") score -= 3;
    if (r.cpufreq.available && r.cpufreq.current_governor != "performance") score -= 12;
    if (r.thp_enabled == "always") score -= 5;
    if (!r.has_nonstop_tsc) score -= 8;
    if (r.swap_used_kib > (512ULL * 1024ULL)) score -= 8;
    if (r.l3_groups.size() > 1) score -= 4;
    if (score < 0) score = 0;
    if (score > 100) score = 100;
    return score;
}

std::string latency_grade(int score) {
    if (score >= 90) return "A";
    if (score >= 75) return "B";
    if (score >= 55) return "C";
    return "D";
}

LatencyReport analyze_latency_with_host(const Host& h, bool check_io) {
    LatencyReport r;
    r.cpu_model = h.cpu_model;
    r.cpu_vendor = h.cpu_vendor;
    r.physical_cores = static_cast<int>(h.cores.size());
    r.logical_cpus = h.logical_cpus;
    r.threads_per_core = h.threads_per_core;
    r.kvm_device = h.kvm_device;
    r.kvm_ignore_msrs = h.kvm_ignore_msrs;
    r.kvm_report_ignored_msrs = h.kvm_report_ignored_msrs;
    r.has_nonstop_tsc = h.has_nonstop_tsc;
    r.has_avic = h.has_avic;
    r.has_npt = h.has_npt;
    r.kernel_version = h.kernel;
    r.io_uring_ready = check_io && qemu_uring_available("qemu-system-x86_64");
    if (h.hugepage_size_kib == 2048) {
        r.hugepages_2m_total = h.hugepages_total;
        r.hugepages_2m_free = h.hugepages_free;
    }
    r.swap_total_kib = h.swap_total_kib;
    r.swap_used_kib = h.swap_total_kib >= h.swap_free_kib ? (h.swap_total_kib - h.swap_free_kib) : 0;
    r.thp_enabled = parse_bracketed(read_file("/sys/kernel/mm/transparent_hugepage/enabled"));
    r.sched_rt_runtime_us = std::strtoll(read_trim("/proc/sys/kernel/sched_rt_runtime_us").c_str(), nullptr, 10);

    probe_l3_topology(r, h);
    probe_cpufreq(r.cpufreq);
    plan_core_split(r, h);
    build_advice(r);
    r.jitter_score = compute_jitter_score(r);
    r.grade = latency_grade(r.jitter_score);
    return r;
}

LatencyReport analyze_latency() {
    return analyze_latency_with_host(probe_host(ProbeScope::Scheduling));
}

std::string latency_to_json(const LatencyReport& r) {
    JsonWriter w;
    w.begin_object();
    w.kv("cpu_model", r.cpu_model)
     .kv("cpu_vendor", r.cpu_vendor)
     .kv("physical_cores", r.physical_cores)
     .kv("logical_cpus", r.logical_cpus)
     .kv("threads_per_core", r.threads_per_core)
     .kv("unified_l3", r.unified_l3)
     .kv("kernel", r.kernel_version)
     .kv("io_uring_ready", r.io_uring_ready)
     .kv("thp_enabled", r.thp_enabled)
     .kv("kvm_device", r.kvm_device)
     .kv("kvm_ignore_msrs", r.kvm_ignore_msrs)
     .kv("kvm_report_ignored_msrs", r.kvm_report_ignored_msrs)
     .kv("nonstop_tsc", r.has_nonstop_tsc)
     .kv("avic", r.has_avic)
     .kv("npt", r.has_npt)
     .kv("hugepages_2m_total", r.hugepages_2m_total)
     .kv("hugepages_2m_free", r.hugepages_2m_free)
     .kv("swap_total_kib", r.swap_total_kib)
     .kv("swap_used_kib", r.swap_used_kib)
     .kv("sched_rt_runtime_us", r.sched_rt_runtime_us)
     .kv("jitter_score", r.jitter_score)
     .kv("grade", r.grade);

    w.key("l3_groups").begin_array();
    for (const auto& g : r.l3_groups) {
        w.begin_object().kv("level", g.level).kv("size", g.size).key("cpus").begin_array();
        for (int c : g.shared_cpus) w.number(c);
        w.end_array().end_object();
    }
    w.end_array();

    w.key("cpufreq").begin_object();
    w.kv("available", r.cpufreq.available)
     .kv("driver", r.cpufreq.driver)
     .kv("current_governor", r.cpufreq.current_governor)
     .kv("epp", r.cpufreq.epp)
     .kv("min_khz", r.cpufreq.min_khz)
     .kv("max_khz", r.cpufreq.max_khz)
     .kv("cur_khz", r.cpufreq.cur_khz)
     .key("governors").begin_array();
    for (const auto& g : r.cpufreq.governors) w.string(g);
    w.end_array().end_object();

    w.key("recommended_vcpu_cpus").begin_array();
    for (int c : r.recommended_vcpu_cpus) w.number(c);
    w.end_array();

    w.key("recommended_host_cpus").begin_array();
    for (int c : r.recommended_host_cpus) w.number(c);
    w.end_array();

    w.key("findings").begin_array();
    for (const auto& f : r.findings) w.string(f);
    w.end_array();

    w.key("actions").begin_array();
    for (const auto& a : r.actions) w.string(a);
    w.end_array();

    w.end_object();
    return w.take();
}

int latency_cli(int argc, char** argv) {
    if (argc == 3 && std::string_view(argv[2]) == "--dashboard") {
        const auto host = probe_host(ProbeScope::Scheduling);
        const auto report = analyze_latency_with_host(host, false);
        JsonWriter writer;
        writer.begin_object().kv("jitter_score", report.jitter_score).kv("grade", report.grade);
        double load = 0;
        if (::getloadavg(&load, 1) == 1) writer.kv("load_avg", load);
        writer.key("memory").begin_object().kv("total_kib", host.mem_total_kib).kv("available_kib", host.mem_available_kib).end_object();
        writer.key("hugepages").begin_object().kv("2m_free", report.hugepages_2m_free).kv("2m_total", report.hugepages_2m_total).end_object();
        writer.key("ksm").begin_object().kv("running", read_u64("/sys/kernel/mm/ksm/run") == 1).end_object().end_object();
        std::printf("%s\n", writer.str().c_str());
        return 0;
    }
    LatencyReport r = analyze_latency();
    std::printf("%s\n", latency_to_json(r).c_str());
    return 0;
}

int rebalance_cli(int argc, char** argv) {
    Args a = parse_args(argc, argv, 2);
    int64_t pid = 0;
    if (!parse_i64(a.get("pid"), pid) || pid <= 0) {
        std::fprintf(stderr, "usage: hayate-engine rebalance --pid N [--dry-run]\n");
        return 2;
    }
    bool dry_run = a.flag("dry-run");
    std::string task_dir = "/proc/" + std::to_string(pid) + "/task";
    auto entries = list_dir(task_dir);
    if (entries.empty()) {
        std::fprintf(stderr, "hayate-engine rebalance: pid %lld not found\n", static_cast<long long>(pid));
        return 1;
    }

    // Read SMT sibling lists per CPU from sysfs.
    std::map<int, std::vector<int>> siblings;
    for (const auto& name : list_dir("/sys/devices/system/cpu")) {
        if (name.rfind("cpu", 0) != 0 || name.size() == 3) continue;
        bool digits = true;
        for (size_t i = 3; i < name.size(); ++i) {
            if (name[i] < '0' || name[i] > '9') { digits = false; break; }
        }
        if (!digits) continue;
        int cpu = std::atoi(name.c_str() + 3);
        std::string sib_s = trim(read_file("/sys/devices/system/cpu/" + name + "/topology/thread_siblings_list"));
        if (!sib_s.empty()) siblings[cpu] = parse_cpu_list(sib_s);
    }

    struct TInfo { int tid; std::string comm; std::vector<int> allowed; bool is_vcpu; };
    std::vector<TInfo> threads;
    std::set<int> busy_cpus;
    for (const auto& tname : entries) {
        int tid = std::atoi(tname.c_str());
        if (tid <= 0) continue;
        std::string comm = trim(read_file(task_dir + "/" + tname + "/comm"));
        std::string status = read_file(task_dir + "/" + tname + "/status");
        std::vector<int> allowed;
        for (const auto& line : split(status, '\n')) {
            if (line.rfind("Cpus_allowed_list:", 0) == 0) {
                allowed = parse_cpu_list(trim(line.substr(18)));
                break;
            }
        }
        bool is_vcpu = (comm.rfind("CPU ", 0) == 0 && comm.find("/KVM") != std::string::npos);
        if (is_vcpu) {
            for (int c : allowed) {
                busy_cpus.insert(c);
                auto it = siblings.find(c);
                if (it != siblings.end()) {
                    for (int s : it->second) busy_cpus.insert(s);
                }
            }
        }
        threads.push_back({tid, std::move(comm), std::move(allowed), is_vcpu});
    }

    cpu_set_t available;
    if (::sched_getaffinity(0, sizeof(available), &available) != 0) {
        std::perror("sched_getaffinity");
        return 1;
    }
    std::vector<int> target;
    for (const auto& [cpu, sibs] : siblings) {
        if (cpu >= 0 && cpu < CPU_SETSIZE && CPU_ISSET(cpu, &available) && !busy_cpus.count(cpu)) target.push_back(cpu);
    }

    cpu_set_t mask;
    CPU_ZERO(&mask);
    for (int c : target) {
        if (c >= 0 && c < CPU_SETSIZE) CPU_SET(c, &mask);
    }

    int moved = 0, failed = 0;
    JsonWriter w;
    w.begin_object();
    w.kv("pid", pid).kv("dry_run", dry_run).kv("scanned", static_cast<int>(threads.size()));
    w.key("target_cpus").begin_array();
    for (int c : target) w.number(c);
    w.end_array();
    w.key("actions").begin_array();
    if (!target.empty()) {
        for (const auto& t : threads) {
            if (t.is_vcpu) continue;
            bool overlaps = false;
            for (int c : t.allowed) if (busy_cpus.count(c)) { overlaps = true; break; }
            if (!overlaps) continue;
            bool ok = dry_run || (::sched_setaffinity(t.tid, sizeof(mask), &mask) == 0);
            if (ok) ++moved; else ++failed;
            w.begin_object().kv("tid", t.tid).kv("comm", t.comm).kv("applied", ok).end_object();
        }
    }
    w.end_array();
    w.kv("moved", moved).kv("failed", failed).end_object();
    std::printf("%s\n", w.str().c_str());
    return failed > 0 ? 1 : 0;
}

} // namespace hayate
