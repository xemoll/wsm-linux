#include "bench.hpp"

#include "json.hpp"
#include "planner.hpp"
#include "probe.hpp"
#include "util.hpp"

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <memory>
#include <string>
#include <vector>

namespace hayate {

namespace {

struct Stats {
    double min_us = 0, median_us = 0, mean_us = 0, p95_us = 0, max_us = 0;
};

Stats compute_stats(std::vector<double> ns) {
    Stats s;
    if (ns.empty()) return s;
    std::sort(ns.begin(), ns.end());
    double sum = 0;
    for (double v : ns) sum += v;
    s.min_us = ns.front() / 1000.0;
    s.max_us = ns.back() / 1000.0;
    s.median_us = ns[ns.size() / 2] / 1000.0;
    s.p95_us = ns[static_cast<size_t>(0.95 * static_cast<double>(ns.size() - 1))] / 1000.0;
    s.mean_us = sum / static_cast<double>(ns.size()) / 1000.0;
    return s;
}

void write_stats(JsonWriter& w, const char* key, const Stats& s) {
    w.key(key).begin_object();
    w.kv("min_us", s.min_us).kv("median_us", s.median_us).kv("mean_us", s.mean_us).kv("p95_us", s.p95_us).kv("max_us", s.max_us);
    w.end_object();
}

template <typename F>
Stats measure(int iterations, F&& fn) {
    std::vector<double> samples;
    samples.reserve(static_cast<size_t>(iterations));
    for (int i = 0; i < iterations; ++i) {
        auto t0 = std::chrono::steady_clock::now();
        fn();
        auto t1 = std::chrono::steady_clock::now();
        samples.push_back(static_cast<double>(std::chrono::duration_cast<std::chrono::nanoseconds>(t1 - t0).count()));
    }
    return compute_stats(std::move(samples));
}

} // namespace

int bench_cli(int argc, char** argv) {
    Args a = parse_args(argc, argv, 2);
    int64_t n = 200;
    parse_i64(a.get("iterations", "200"), n);
    if (n < 1) n = 1;
    if (n > 100000) n = 100000;
    const int iterations = static_cast<int>(n);
    const int probe_iterations = std::min(iterations, 30);

    Host host = probe_host();
    Stats probe_stats = measure(probe_iterations, [] { volatile auto h = probe_host(); (void)h; });

    std::unique_ptr<FILE, int (*)(FILE*)> disk(std::tmpfile(), &std::fclose);
    if (!disk) {
        std::perror("bench: tmpfile");
        return 1;
    }
    PlanSpec spec;
    spec.name = "bench";
    spec.vm_dir = "/tmp/hayate-bench";
    spec.disk = "/proc/self/fd/" + std::to_string(fileno(disk.get()));
    spec.opencore = "/dev/null";
    spec.ovmf_code = "/dev/null";
    spec.ovmf_vars = "/dev/null";
    spec.profile = "kaze";
    const auto storage = probe_storage(spec.disk);
    auto make_plan = [&] { return build_plan(host, spec, storage, false); };
    Plan plan = make_plan();
    if (!plan.errors.empty()) {
        std::fprintf(stderr, "bench: %s\n", plan.errors.front().c_str());
        return 1;
    }
    Stats plan_stats = measure(iterations, make_plan);
    Stats plan_json_stats = measure(iterations, [&] { volatile auto s = plan_to_json(plan); (void)s; });
    std::string pj = plan_to_json(plan);
    Stats parse_stats = measure(iterations, [&] { volatile auto v = json_parse(pj); (void)v; });
    Stats argv_stats = measure(iterations, [&] {
        std::vector<std::string> copy = plan.argv;
        volatile size_t sz = copy.size();
        (void)sz;
    });

    JsonWriter w;
    w.begin_object();
    w.kv("version", "0.1.0");
    w.kv("iterations", iterations);
    w.kv("probe_iterations", probe_iterations);
    write_stats(w, "probe", probe_stats);
    write_stats(w, "plan", plan_stats);
    write_stats(w, "plan_to_json", plan_json_stats);
    write_stats(w, "json_parse", parse_stats);
    write_stats(w, "argv_copy", argv_stats);
    w.kv("argv_len", static_cast<int>(plan.argv.size()));
    w.kv("host_cores", static_cast<int>(host.cores.size()));
    w.end_object();
    std::printf("%s\n", w.str().c_str());
    return 0;
}

} // namespace hayate
