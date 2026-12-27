#include "memopt.hpp"

#include "json.hpp"
#include "util.hpp"

#include <algorithm>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <sstream>
#include <unistd.h>

namespace hayate {

namespace {

uint64_t read_u64_file(const std::string& path, bool* ok = nullptr) {
    bool read_ok = false;
    std::string s = trim(read_file(path, &read_ok));
    if (!read_ok || s.empty()) {
        if (ok) *ok = false;
        return 0;
    }
    if (ok) *ok = true;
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

uint64_t parse_kib_value(const std::string& line_val) {
    std::istringstream iss(line_val);
    uint64_t v = 0;
    iss >> v;
    return v;
}

void probe_meminfo(MemOptReport& r) {
    std::string content = read_file("/proc/meminfo");
    for (const auto& line : split(content, '\n')) {
        auto colon = line.find(':');
        if (colon == std::string::npos) continue;
        std::string key = line.substr(0, colon);
        uint64_t val = parse_kib_value(line.substr(colon + 1));
        if (key == "MemTotal") r.mem_total_kib = val;
        else if (key == "MemAvailable") r.mem_available_kib = val;
        else if (key == "Cached") r.mem_cached_kib = val;
        else if (key == "SwapTotal") r.swap_total_kib = val;
        else if (key == "SwapFree") r.swap_free_kib = val;
        else if (key == "HugePages_Total") r.hugepages_2m_total = val;
        else if (key == "HugePages_Free") r.hugepages_2m_free = val;
    }
    r.hugepages_1g_total = read_u64_file("/sys/kernel/mm/hugepages/hugepages-1048576kB/nr_hugepages");
    r.hugepages_1g_free = read_u64_file("/sys/kernel/mm/hugepages/hugepages-1048576kB/free_hugepages");
}

void probe_ksm(KsmInfo& k) {
    k.page_size_bytes = static_cast<uint64_t>(std::max<long>(4096, ::sysconf(_SC_PAGESIZE)));
    if (!dir_exists("/sys/kernel/mm/ksm")) return;
    k.supported = true;
    k.running = read_u64_file("/sys/kernel/mm/ksm/run") == 1;
    k.pages_shared = read_u64_file("/sys/kernel/mm/ksm/pages_shared");
    k.pages_sharing = read_u64_file("/sys/kernel/mm/ksm/pages_sharing");
    k.pages_unshared = read_u64_file("/sys/kernel/mm/ksm/pages_unshared");
    k.pages_volatile = read_u64_file("/sys/kernel/mm/ksm/pages_volatile");
    k.full_scans = read_u64_file("/sys/kernel/mm/ksm/full_scans");
    k.pages_to_scan = read_u64_file("/sys/kernel/mm/ksm/pages_to_scan");
    k.sleep_millisecs = read_u64_file("/sys/kernel/mm/ksm/sleep_millisecs");
}

void probe_zram(std::vector<ZramDevice>& out) {
    for (const auto& name : list_dir("/sys/block")) {
        if (name.rfind("zram", 0) != 0) continue;
        std::string base = "/sys/block/" + name;
        std::string mm_stat = trim(read_file(base + "/mm_stat"));
        if (mm_stat.empty()) continue;
        ZramDevice d;
        d.name = name;
        std::istringstream iss(mm_stat);
        iss >> d.orig_data_bytes >> d.compr_data_bytes >> d.mem_used_bytes;
        d.comp_algorithm = parse_bracketed(read_file(base + "/comp_algorithm"));
        out.push_back(std::move(d));
    }
    std::sort(out.begin(), out.end(), [](const ZramDevice& a, const ZramDevice& b) {
        return a.name < b.name;
    });
}

void probe_zswap(ZswapInfo& z) {
    if (!dir_exists("/sys/module/zswap/parameters")) return;
    z.supported = true;
    std::string en = trim(read_file("/sys/module/zswap/parameters/enabled"));
    z.enabled = (en == "Y" || en == "1");
    z.compressor = trim(read_file("/sys/module/zswap/parameters/compressor"));
    z.max_pool_percent = read_u64_file("/sys/module/zswap/parameters/max_pool_percent");
}

void probe_thp(ThpInfo& t) {
    t.enabled = parse_bracketed(read_file("/sys/kernel/mm/transparent_hugepage/enabled"));
    t.defrag = parse_bracketed(read_file("/sys/kernel/mm/transparent_hugepage/defrag"));
}

void probe_process(int pid, ProcessMemInfo& p) {
    p.pid = pid;
    if (pid <= 0) return;
    bool ok = false;
    std::string status = read_file("/proc/" + std::to_string(pid) + "/status", &ok);
    if (!ok || status.empty()) return;
    p.found = true;
    for (const auto& line : split(status, '\n')) {
        auto colon = line.find(':');
        if (colon == std::string::npos) continue;
        std::string key = line.substr(0, colon);
        std::string val = trim(line.substr(colon + 1));
        if (key == "Name") p.comm = val;
        else if (key == "VmSize") p.vm_size_kib = parse_kib_value(val);
        else if (key == "VmRSS") p.vm_rss_kib = parse_kib_value(val);
        else if (key == "VmPeak") p.vm_peak_kib = parse_kib_value(val);
        else if (key == "RssAnon") p.rss_anon_kib = parse_kib_value(val);
        else if (key == "RssFile") p.rss_file_kib = parse_kib_value(val);
        else if (key == "RssShmem") p.rss_shmem_kib = parse_kib_value(val);
        else if (key == "VmSwap") p.vm_swap_kib = parse_kib_value(val);
        else if (key == "VmPTE") p.vm_pte_kib = parse_kib_value(val);
        else if (key == "Threads") p.threads = std::atoi(val.c_str());
        else if (key == "voluntary_ctxt_switches") p.voluntary_ctxt_switches = parse_kib_value(val);
        else if (key == "nonvoluntary_ctxt_switches") p.nonvoluntary_ctxt_switches = parse_kib_value(val);
    }
}

void build_recommendations(MemOptReport& r) {
    if (r.ksm.supported && !r.ksm.running) {
        r.recommendations.push_back(
            "KSM is available but disabled; enabling /sys/kernel/mm/ksm/run=1 lets profile 'shizuku' merge duplicate guest pages");
    }
    if (r.zram.empty() && !r.zswap.enabled) {
        r.recommendations.push_back(
            "neither zram nor zswap is active; enabling zram (zstd) compresses cold guest pages in RAM");
    }
    if (r.hugepages_2m_total == 0 && r.mem_total_kib >= (16ULL << 20)) {
        r.recommendations.push_back(
            "no 2 MiB hugepages allocated; for maximum performance run 'sudo hayate tune --apply --hugepages 8192'");
    }
    if (r.thp.enabled == "always") {
        r.recommendations.push_back(
            "THP is 'always'; 'madvise' reduces latency spikes for QEMU VMs while still optimizing large anonymous maps");
    }
    if (r.process.found && r.process.vm_swap_kib > 65536) {
        r.recommendations.push_back(
            "target process has >64 MiB swapped out; lower guest memory or allocate hugepages to eliminate swap jitter");
    }
}

} // namespace

MemOptReport probe_memopt(int pid) {
    MemOptReport r;
    probe_meminfo(r);
    probe_ksm(r.ksm);
    probe_zram(r.zram);
    probe_zswap(r.zswap);
    probe_thp(r.thp);
    probe_process(pid, r.process);
    build_recommendations(r);
    return r;
}

std::string memopt_to_json(const MemOptReport& r) {
    JsonWriter w;
    w.begin_object();
    w.key("memory").begin_object();
    w.kv("total_kib", r.mem_total_kib)
     .kv("available_kib", r.mem_available_kib)
     .kv("cached_kib", r.mem_cached_kib)
     .kv("swap_total_kib", r.swap_total_kib)
     .kv("swap_free_kib", r.swap_free_kib)
     .kv("hugepages_2m_total", r.hugepages_2m_total)
     .kv("hugepages_2m_free", r.hugepages_2m_free)
     .kv("hugepages_1g_total", r.hugepages_1g_total)
     .kv("hugepages_1g_free", r.hugepages_1g_free);
    w.end_object();

    w.key("ksm").begin_object();
    w.kv("supported", r.ksm.supported)
     .kv("running", r.ksm.running)
     .kv("pages_shared", r.ksm.pages_shared)
     .kv("pages_sharing", r.ksm.pages_sharing)
     .kv("pages_unshared", r.ksm.pages_unshared)
     .kv("pages_volatile", r.ksm.pages_volatile)
     .kv("full_scans", r.ksm.full_scans)
     .kv("pages_to_scan", r.ksm.pages_to_scan)
     .kv("sleep_millisecs", r.ksm.sleep_millisecs)
     .kv("saved_bytes", r.ksm.saved_bytes());
    w.end_object();

    w.key("zram").begin_array();
    for (const auto& d : r.zram) {
        w.begin_object();
        w.kv("name", d.name)
         .kv("orig_data_bytes", d.orig_data_bytes)
         .kv("compr_data_bytes", d.compr_data_bytes)
         .kv("mem_used_bytes", d.mem_used_bytes)
         .kv("comp_algorithm", d.comp_algorithm)
         .kv("ratio", d.ratio());
        w.end_object();
    }
    w.end_array();

    w.key("zswap").begin_object();
    w.kv("supported", r.zswap.supported)
     .kv("enabled", r.zswap.enabled)
     .kv("compressor", r.zswap.compressor)
     .kv("max_pool_percent", r.zswap.max_pool_percent);
    w.end_object();

    w.key("thp").begin_object();
    w.kv("enabled", r.thp.enabled).kv("defrag", r.thp.defrag);
    w.end_object();

    if (r.process.pid > 0) {
        w.key("process").begin_object();
        w.kv("pid", r.process.pid)
         .kv("found", r.process.found)
         .kv("comm", r.process.comm)
         .kv("vm_size_kib", r.process.vm_size_kib)
         .kv("vm_rss_kib", r.process.vm_rss_kib)
         .kv("vm_peak_kib", r.process.vm_peak_kib)
         .kv("rss_anon_kib", r.process.rss_anon_kib)
         .kv("rss_file_kib", r.process.rss_file_kib)
         .kv("rss_shmem_kib", r.process.rss_shmem_kib)
         .kv("vm_swap_kib", r.process.vm_swap_kib)
         .kv("vm_pte_kib", r.process.vm_pte_kib)
         .kv("threads", r.process.threads)
         .kv("voluntary_ctxt_switches", r.process.voluntary_ctxt_switches)
         .kv("nonvoluntary_ctxt_switches", r.process.nonvoluntary_ctxt_switches);
        w.end_object();
    }

    w.key("recommendations").begin_array();
    for (const auto& rec : r.recommendations) w.string(rec);
    w.end_array();
    w.end_object();
    return w.take();
}

int memopt_cli(int argc, char** argv) {
    Args a = parse_args(argc, argv, 2);
    int64_t pid = 0;
    if (a.has("pid")) {
        if (!parse_i64(a.get("pid"), pid) || pid <= 0) {
            std::fprintf(stderr, "invalid --pid value\n");
            return 2;
        }
    }
    MemOptReport r = probe_memopt(static_cast<int>(pid));
    std::printf("%s\n", memopt_to_json(r).c_str());
    return 0;
}

} // namespace hayate
