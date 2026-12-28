#include "bench.hpp"
#include "json.hpp"
#include "memopt.hpp"
#include "planner.hpp"
#include "probe.hpp"
#include "qmp.hpp"
#include "runner.hpp"
#include "scheduler.hpp"
#include "util.hpp"

#include <cstdio>
#include <string>

namespace {
void usage() {
    std::printf(
        "hayate-engine 0.1.0 - Hayate native VM engine (C++23)\n"
        "\n"
        "Usage:\n"
        "  hayate-engine probe\n"
        "  hayate-engine storage PATH\n"
        "  hayate-engine snapshot\n"
        "  hayate-engine plan [options]\n"
        "  hayate-engine run --plan PLAN.json [--state FILE] [--events FILE] [--affinity auto|off]\n"
        "  hayate-engine qmp --socket PATH <status|ping|pause|resume|quit|powerdown|reset|balloon|set-balloon|block|cpus|screendump|send-key|hmp|execute>\n"
        "  hayate-engine memopt [--pid N]\n"
        "  hayate-engine latency [--dashboard]\n"
        "  hayate-engine rebalance --pid N [--dry-run]\n"
        "  hayate-engine bench [--iterations N]\n"
        "  hayate-engine version\n"
        "\n"
        "Plan options:\n"
        "  --name NAME --profile kaze|hayate|shizuku --cpus N --memory MIB --install\n"
        "  --vm-dir DIR --disk FILE --opencore FILE --ovmf-code FILE --ovmf-vars FILE\n"
        "  [--base-system FILE] [--qemu-bin FILE] [--gpu vmware-svga|std|none] [--resolution WxH]\n"
        "  [--vnc HOST:DISPLAY | --vnc ''] [--display vnc|gtk|sdl] [--keymap LAYOUT] [--mouse tablet|mouse|both]\n"
        "  [--ssh-port N] [--guest-ssh-port N] [--audio-on|--audio-off] [--audio-backend auto|pipewire|pa|alsa|none] [--audio-device usb-audio|hda|both]\n"
        "  [--hugepages|--no-hugepages] [--cache auto|none|writeback|unsafe]\n"
        "  [--aio auto|io_uring|threads] [--disk-bus sata|nvme|virtio] [--cpu-model macos|host]\n"
        "  [--extra-arg VALUE]...\n");
}
} // namespace

int main(int argc, char** argv) {
    if (argc < 2) {
        usage();
        return 2;
    }
    std::string cmd = argv[1];
    try {
        if (cmd == "storage" && argc == 3) {
            hayate::JsonWriter writer;
            hayate::probe_storage(argv[2]).write_json(writer);
            std::printf("%s\n", writer.str().c_str());
            return 0;
        }
        if (cmd == "probe") {
            hayate::Host h = hayate::probe_host();
            std::printf("%s\n", hayate::host_to_json(h).c_str());
            return 0;
        }
        if (cmd == "snapshot") {
            // Host probe + scheduling/latency analysis in a single fork/exec.
            hayate::Host h = hayate::probe_host();
            hayate::LatencyReport r = hayate::analyze_latency_with_host(h);
            hayate::JsonWriter w;
            w.reserve(8192);
            w.begin_object();
            w.key("host");
            w.raw(hayate::host_to_json(h));
            w.key("latency");
            w.raw(hayate::latency_to_json(r));
            w.end_object();
            std::printf("%s\n", w.str().c_str());
            return 0;
        }
        if (cmd == "plan") {
            hayate::Args a = hayate::parse_args(argc, argv, 2);
            hayate::Host h = hayate::probe_host(hayate::ProbeScope::Planning);
            hayate::PlanSpec spec = hayate::spec_from_args(a);
            hayate::Plan plan = hayate::build_plan(h, spec);
            std::printf("%s\n", hayate::plan_to_json(plan).c_str());
            return 0;
        }
        if (cmd == "run") return hayate::runner_cli(argc, argv);
        if (cmd == "qmp") return hayate::qmp_cli(argc, argv);
        if (cmd == "memopt") return hayate::memopt_cli(argc, argv);
        if (cmd == "latency") return hayate::latency_cli(argc, argv);
        if (cmd == "rebalance") return hayate::rebalance_cli(argc, argv);
        if (cmd == "bench") return hayate::bench_cli(argc, argv);
        if (cmd == "version" || cmd == "--version") {
            std::printf("hayate-engine 0.1.0\n");
            return 0;
        }
        if (cmd == "help" || cmd == "--help" || cmd == "-h") {
            usage();
            return 0;
        }
        std::fprintf(stderr, "unknown command: %s\n", cmd.c_str());
        usage();
        return 2;
    } catch (const std::exception& e) {
        std::fprintf(stderr, "hayate-engine: %s\n", e.what());
        return 1;
    }
}
