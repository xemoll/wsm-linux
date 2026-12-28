#include "runner.hpp"

#include "json.hpp"
#include "probe.hpp"
#include "qmp.hpp"
#include "util.hpp"

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <map>
#include <set>
#include <sched.h>
#include <string>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>
#include <vector>

namespace hayate {

namespace {

struct AffinityRule {
    std::string mode = "vcpu";
    std::vector<std::vector<int>> vcpu;
    std::vector<int> emulator;
    std::vector<int> iothread;
};

struct EventLog {
    std::string path;
    bool write_line(const JsonWriter& w) const {
        if (path.empty()) return true;
        std::string line = w.str();
        line.push_back('\n');
        int fd = ::open(path.c_str(), O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
        if (fd < 0) return false;
        ssize_t n = ::write(fd, line.data(), line.size());
        ::close(fd);
        return n == static_cast<ssize_t>(line.size());
    }
};

void parse_affinity(const JsonValue& plan, AffinityRule& rule) {
    const JsonValue* aff = plan.find("affinity");
    cpu_set_t allowed;
    if (!aff || !aff->is_object() || ::sched_getaffinity(0, sizeof(allowed), &allowed) != 0) return;
    auto allowed_cpus = [&](const JsonValue& values) {
        std::vector<int> cpus;
        if (!values.is_array()) return cpus;
        for (const auto& value : values.as_array()) {
            const auto cpu = value.as_int(-1);
            if (cpu >= 0 && cpu < CPU_SETSIZE && CPU_ISSET(cpu, &allowed)) cpus.push_back(static_cast<int>(cpu));
        }
        return cpus;
    };
    rule.mode = aff->find("mode") ? aff->find("mode")->as_string("vcpu") : "vcpu";
    if (const JsonValue* vc = aff->find("vcpu"); vc && vc->is_array()) {
        for (const auto& group : vc->as_array()) rule.vcpu.push_back(allowed_cpus(group));
    }
    if (const JsonValue* em = aff->find("emulator"); em && em->is_array()) {
        rule.emulator = allowed_cpus(*em);
    }
    if (const JsonValue* io = aff->find("iothread"); io && io->is_array()) {
        rule.iothread = allowed_cpus(*io);
    }
}

bool apply_affinity_to_tid(int tid, const std::vector<int>& cpus) {
    if (cpus.empty()) return false;
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int c : cpus) {
        if (c >= 0 && c < CPU_SETSIZE) CPU_SET(c, &set);
    }
    return ::sched_setaffinity(tid, sizeof(set), &set) == 0;
}

const std::vector<int>& cpus_for_comm(const std::string& comm, const AffinityRule& rule, bool& is_vcpu, int& vcpu_idx) {
    is_vcpu = false;
    vcpu_idx = -1;
    if (comm.rfind("CPU ", 0) == 0) {
        auto slash = comm.find("/KVM");
        if (slash != std::string::npos) {
            int idx = std::atoi(comm.substr(4, slash - 4).c_str());
            if (idx >= 0 && idx < static_cast<int>(rule.vcpu.size())) {
                is_vcpu = true;
                vcpu_idx = idx;
                return rule.vcpu[static_cast<size_t>(idx)];
            }
        }
    }
    if (comm.find("iothread") != std::string::npos) {
        if (!rule.iothread.empty()) return rule.iothread;
        return rule.emulator;
    }
    return rule.emulator;
}

struct PinStats {
    int pinned_vcpu = 0;
    int pinned_other = 0;
    int failures = 0;
};

// Scan /proc/<pid>/task and pin newly seen threads. `seen` maps tid -> assigned mask hash (unused) / just set of tids.
void scan_and_pin(pid_t pid, const AffinityRule& rule, std::set<int>& seen, PinStats& stats, EventLog& events, bool emit) {
    std::string task_dir = "/proc/" + std::to_string(pid) + "/task";
    auto tids = list_dir(task_dir);
    JsonWriter ev;
    int pinned_now = 0;
    if (emit) {
        ev.begin_object();
        ev.kv("ts", unix_time_now());
        ev.kv("event", "affinity");
        ev.kv("mode", rule.mode);
        ev.key("threads").begin_array();
    }
    for (const auto& name : tids) {
        int tid = std::atoi(name.c_str());
        if (tid <= 0 || seen.count(tid)) continue;
        std::string comm = trim(read_file(task_dir + "/" + name + "/comm"));
        if (comm.empty()) continue;
        bool is_vcpu = false;
        int vcpu_idx = -1;
        const auto& cpus = cpus_for_comm(comm, rule, is_vcpu, vcpu_idx);
        if (cpus.empty() || (!is_vcpu && rule.mode != "full")) continue;
        if (apply_affinity_to_tid(tid, cpus)) {
            seen.insert(tid);
            ++pinned_now;
            if (is_vcpu) ++stats.pinned_vcpu; else ++stats.pinned_other;
            if (emit) {
                ev.begin_object();
                ev.kv("tid", tid).kv("comm", comm).kv("vcpu", vcpu_idx);
                ev.key("cpus").begin_array();
                for (int c : cpus) ev.number(c);
                ev.end_array();
                ev.end_object();
            }
        } else {
            if (errno != ESRCH) ++stats.failures;
        }
    }
    if (emit && pinned_now > 0) {
        ev.end_array();
        ev.end_object();
        events.write_line(ev);
    }
}

std::string validate_launch(const JsonValue& plan, std::vector<std::string>& args, const std::string& dir) {
    if (const auto* errors = plan.find("errors"); errors && (!errors->is_array() || !errors->as_array().empty())) {
        return "saved plan contains errors";
    }
    const auto* qmp = plan.find("qmp");
    if (qmp && (!qmp->is_string() || qmp->as_string().empty() || qmp->as_string().size() >= sizeof(sockaddr_un::sun_path) ||
                qmp->as_string().find_first_of(",\0", 0, 2) != std::string::npos)) return "invalid QMP path";
    const auto* memory = plan.find("memory_mib");
    const auto* backend = plan.find("memory_backend");
    const auto* huge = backend ? backend->find("hugepages") : nullptr;
    const bool pooled = huge && huge->as_bool();
    if (memory && (!memory->is_int() || memory->as_int() <= 0)) return "invalid memory_mib";
    if (backend && (!memory || !huge || !huge->is_bool() || !backend->find("kind") ||
                    backend->at("kind").as_string("") != (pooled ? "hugepages" : "ram"))) {
        return "invalid memory backend";
    }
    const uint64_t required = memory ? memory->as_int() : 0;
    const auto size = std::to_string(required) + "M";
    bool has_size = false, has_backend = false, has_image = false, has_qmp = false;
    for (size_t index = 1; index < args.size(); ++index) {
        const auto& option = args[index];
        if (option != "-m" && option != "-object" && option != "-drive" && option != "-qmp") continue;
        if (++index == args.size()) return "missing argument for " + option;
        auto& value = args[index];
        if (option == "-qmp") {
            if (!qmp || has_qmp || value != "unix:" + qmp->as_string() + ",server=on,wait=off") {
                return "QMP address does not match plan";
            }
            has_qmp = true;
            continue;
        }
        if (option == "-m") {
            if (memory && (has_size || value != size)) return "-m does not match memory_mib";
            has_size = true;
            continue;
        }
        auto fields = split(value, ',');
        const auto has = [&](const std::string& field) { return std::find(fields.begin(), fields.end(), field) != fields.end(); };
        const auto count = [&](std::string_view key) {
            return std::count_if(fields.begin(), fields.end(), [&](const auto& field) { return field.starts_with(key); });
        };
        if (option == "-object" && has("id=ram") && memory) {
            if (has_backend || count("id=") != 1 || count("size=") != 1 || !has("size=" + size) ||
                fields.front() != (pooled ? "memory-backend-file" : "memory-backend-ram") ||
                (pooled && (!has("mem-path=/dev/hugepages") || count("mem-path=") != 1))) {
                return "RAM object does not match memory backend";
            }
            has_backend = true;
        }
        if (option != "-drive" || !has("id=MacHDD")) continue;
        if (has_image || count("id=") != 1 || count("file=") != 1 || count("aio=") > 1) return "ambiguous MacHDD drive";
        has_image = true;
        for (auto& field : fields) {
            if (field.starts_with("file=")) {
                auto path = field.substr(5);
                if (!path.starts_with('/')) path = dir + "/" + path;
                if (auto error = disk_error(path, probe_storage(path)); !error.empty()) return error;
            }
            if (field == "aio=io_uring" && !qemu_uring_available(args.front())) {
                std::fprintf(stderr, "io_uring not verified at launch; using aio=threads for this run\n");
                field = "aio=threads";
                value = join(fields, ",");
            }
        }
    }
    if (plan.find("disk_bus") && !has_image) return "missing MacHDD drive";
    if (qmp && !has_qmp) return "missing QMP argument";
    if (memory) {
        if (!has_size || (backend && !has_backend)) return "incomplete memory arguments";
        Host host;
        read_resources(host);
        const auto* automatic = plan.find("memory_auto");
        const bool auto_memory = automatic && automatic->as_bool();
        const uint64_t available = auto_memory ? host.auto_available_mib() : std::min(host.mem_total_kib, host.mem_available_kib) / 1024;
        const auto reserve = !pooled && auto_memory ? host.reserve_mib() : Host::min_reserve_mib;
        if (pooled && host.hugepages_available_mib() < required) return "not enough free 2 MiB hugepages for saved plan";
        if (available < reserve || (!pooled && required > available - reserve)) {
            return "not enough memory for saved plan: " + std::to_string(available) + " MiB available, " +
                   std::to_string(reserve) + " MiB reserved for Linux";
        }
    }
    return {};
}

bool write_state(const std::string& path, const std::string& status,
                 const JsonValue& plan, pid_t engine_pid, pid_t qemu_pid, int64_t started_at,
                 const std::string& started_iso, const std::string& plan_file,
                 int exit_code, int term_signal, int64_t stopped_at) {
    if (path.empty()) return false;
    JsonWriter w;
    w.begin_object();
    w.kv("name", plan.find("name") ? plan.find("name")->as_string("macos") : std::string("macos"));
    w.kv("profile", plan.find("profile") ? plan.find("profile")->as_string("") : std::string(""));
    w.kv("status", status);
    w.kv("engine_pid", static_cast<int64_t>(engine_pid));
    w.kv("qemu_pid", static_cast<int64_t>(qemu_pid));
    w.kv("pid", static_cast<int64_t>(qemu_pid));
    w.kv("started_at", started_at);
    w.kv("started_at_iso", started_iso);
    if (stopped_at > 0) w.kv("stopped_at", stopped_at);
    if (!plan_file.empty()) w.kv("plan_file", plan_file);
    auto copy = [&](const char* key) {
        if (const JsonValue* v = plan.find(key); v && v->is_string()) w.kv(key, v->as_string());
    };
    copy("qmp");
    copy("vnc");
    copy("cpu_arg");
    if (const JsonValue* sp = plan.find("ssh_port"); sp && sp->is_int()) w.kv("ssh_port", sp->as_int());
    if (const JsonValue* vc = plan.find("vcpus"); vc && vc->is_int()) w.kv("vcpus", vc->as_int());
    if (const JsonValue* mm = plan.find("memory_mib"); mm && mm->is_int()) w.kv("memory_mib", mm->as_int());
    if (const JsonValue* av = plan.find("argv"); av && av->is_array()) {
        w.key("argv").begin_array();
        for (const auto& e : av->as_array()) w.string(e.as_string(""));
        w.end_array();
    }
    if (exit_code >= 0) w.kv("exit_code", exit_code);
    if (term_signal >= 0) w.kv("term_signal", term_signal);
    w.end_object();
    std::string err;
    if (write_file_atomic(path, w.take(), &err)) return true;
    std::fprintf(stderr, "cannot save VM state %s: %s\n", path.c_str(), err.c_str());
    return false;
}

} // namespace

int runner_cli(int argc, char** argv) {
    Args a = parse_args(argc, argv, 2);
    std::string plan_file = a.get("plan");
    if (plan_file.empty()) {
        std::fprintf(stderr, "usage: hayate-engine run --plan PLAN.json [--state FILE] [--events FILE] [--affinity auto|off]\n");
        return 2;
    }
    const std::string plan_dir = dirname_of(plan_file);
    const std::string state_file = a.get("state", plan_dir + "/vm-state.json");
    const std::string lock_file = state_file + ".lock";
    int lock_fd = ::open(lock_file.c_str(), O_CREAT | O_RDWR | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (lock_fd < 0) {
        std::fprintf(stderr, "cannot open VM lock: %s\n", std::strerror(errno));
        return 3;
    }
    if (a.has("locked-stdin")) {
        struct stat expected {}, inherited {};
        if (::fstat(lock_fd, &expected) || ::fstat(STDIN_FILENO, &inherited) ||
            !S_ISREG(inherited.st_mode) || expected.st_dev != inherited.st_dev || expected.st_ino != inherited.st_ino) {
            std::fprintf(stderr, "inherited VM lock does not match %s\n", lock_file.c_str());
            return 3;
        }
        ::close(lock_fd);
        lock_fd = STDIN_FILENO;
    }
    if (::flock(lock_fd, LOCK_EX | LOCK_NB) != 0) {
        std::fprintf(stderr, "VM is already starting or running (lock %s busy)\n", lock_file.c_str());
        return 3;
    }
    bool ok = false;
    std::string text = read_file(plan_file, &ok);
    if (!ok) {
        std::fprintf(stderr, "cannot read plan: %s\n", plan_file.c_str());
        return 2;
    }
    JsonValue plan;
    try {
        plan = json_parse(text);
    } catch (const std::exception& e) {
        std::fprintf(stderr, "invalid plan JSON: %s\n", e.what());
        return 2;
    }
    const JsonValue* argv_v = plan.find("argv");
    if (!argv_v || !argv_v->is_array() || argv_v->as_array().empty()) {
        std::fprintf(stderr, "plan has no argv\n");
        return 2;
    }
    std::vector<std::string> qargv;
    for (const auto& arg : argv_v->as_array()) {
        if (!arg.is_string() || arg.as_string().find('\0') != std::string::npos) {
            std::fprintf(stderr, "invalid argument in plan\n");
            return 2;
        }
        qargv.push_back(arg.as_string());
    }
    if (qargv.front().empty() || qargv.front().starts_with('-')) {
        std::fprintf(stderr, "invalid executable in plan\n");
        return 2;
    }
    if (auto error = validate_launch(plan, qargv, plan_dir); !error.empty()) {
        std::fprintf(stderr, "%s; regenerate with wsm-linux up\n", error.c_str());
        return 2;
    }
    std::get<JsonValue::Object>(plan.v)["argv"] = JsonValue::Array(qargv.begin(), qargv.end());
    std::string events_file = a.get("events", plan_dir + "/events.jsonl");
    std::string qemu_log = a.get("qemu-log", plan_dir + "/qemu.log");
    EventLog events{events_file};

    AffinityRule rule;
    if (a.get("affinity", "auto") != "off") parse_affinity(plan, rule);

    std::string qmp;
    if (const JsonValue* value = plan.find("qmp"); value && value->is_string()) qmp = value->as_string();
    if (a.has("locked-stdin") && qmp != plan_dir + "/qmp.sock") {
        std::fprintf(stderr, "plan belongs to a different VM directory; regenerate it with wsm-linux up\n");
        return 2;
    }
    if (!qmp.empty()) {
        struct stat file {};
        if (::lstat(qmp.c_str(), &file) == 0) {
            if (!S_ISSOCK(file.st_mode)) {
                std::fprintf(stderr, "refusing to replace non-socket at %s\n", qmp.c_str());
                return 3;
            }
            sockaddr_un address {};
            address.sun_family = AF_UNIX;
            if (qmp.size() >= sizeof(address.sun_path)) return 2;
            std::memcpy(address.sun_path, qmp.c_str(), qmp.size() + 1);
            int probe = ::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
            if (probe < 0 || ::connect(probe, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0 || errno != ECONNREFUSED) {
                std::fprintf(stderr, "QMP socket is in use or inaccessible: %s\n", qmp.c_str());
                return 3;
            }
            ::close(probe);
            if (::unlink(qmp.c_str()) != 0) {
                std::fprintf(stderr, "cannot remove stale socket: %s\n", std::strerror(errno));
                return 3;
            }
        } else if (errno != ENOENT) {
            std::fprintf(stderr, "cannot inspect QMP socket: %s\n", std::strerror(errno));
            return 3;
        }
    }

    // Open log for the child's stderr/stdout.
    int log_fd = ::open(qemu_log.c_str(), O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (log_fd < 0) {
        std::fprintf(stderr, "cannot open QEMU log %s: %s\n", qemu_log.c_str(), std::strerror(errno));
        return 1;
    }

    for (auto& arg : qargv) {
        if (arg != "isa-applesmc,osk=${WSM_OSK}") continue;
        const char* value = std::getenv("WSM_OSK");
        if (!value || std::strlen(value) != 64 || std::strchr(value, ',')) {
            std::fprintf(stderr, "Set WSM_OSK to your own 64-byte OSK before launching QEMU (also in the daemon environment for start)\n");
            ::close(log_fd);
            return 2;
        }
        arg = std::string("isa-applesmc,osk=") + value;
    }
    std::vector<char*> cargv;
    cargv.reserve(qargv.size() + 1);
    for (auto& s : qargv) cargv.push_back(s.data());
    cargv.push_back(nullptr);

    sigset_t signals, previous_mask;
    ::sigemptyset(&signals);
    for (int signal : {SIGCHLD, SIGTERM, SIGINT, SIGHUP}) ::sigaddset(&signals, signal);
    if (::sigprocmask(SIG_BLOCK, &signals, &previous_mask) != 0) {
        std::perror("sigprocmask");
        ::close(log_fd);
        return 1;
    }
    for (int signal : {SIGCHLD, SIGTERM, SIGINT, SIGHUP}) ::signal(signal, SIG_DFL);
    int gate[2];
    if (::pipe2(gate, O_CLOEXEC) != 0) {
        std::perror("startup pipe");
        ::sigprocmask(SIG_SETMASK, &previous_mask, nullptr);
        ::close(log_fd);
        return 1;
    }
    pid_t pid = ::fork();
    if (pid < 0) {
        std::fprintf(stderr, "fork failed: %s\n", std::strerror(errno));
        ::close(gate[0]);
        ::close(gate[1]);
        ::sigprocmask(SIG_SETMASK, &previous_mask, nullptr);
        ::close(log_fd);
        return 1;
    }
    if (pid == 0) {
        ::sigprocmask(SIG_SETMASK, &previous_mask, nullptr);
        ::close(gate[1]);
        char ready;
        if (::read(gate[0], &ready, 1) != 1) _exit(1);
        ::close(gate[0]);
        ::setsid();
        int devnull = ::open("/dev/null", O_RDONLY);
        if (devnull >= 0) {
            ::dup2(devnull, STDIN_FILENO);
            if (devnull > 2) ::close(devnull);
        }
        ::dup2(log_fd, STDOUT_FILENO);
        ::dup2(log_fd, STDERR_FILENO);
        if (log_fd > 2) ::close(log_fd);
        if (::chdir(plan_dir.c_str()) != 0) {
            std::perror("cannot enter VM directory");
            _exit(1);
        }
        ::execvp(cargv[0], cargv.data());
        std::fprintf(stderr, "hayate-engine: exec %s failed: %s\n", cargv[0], std::strerror(errno));
        _exit(127);
    }
    ::close(log_fd);

    ::close(gate[0]);
    ::signal(SIGPIPE, SIG_IGN);

    int64_t started_at = unix_time_now();
    std::string started_iso = iso_time_now();
    if (!write_state(state_file, "starting", plan, ::getpid(), pid, started_at, started_iso, plan_file, -1, -1, 0) ||
        ::write(gate[1], "1", 1) != 1) {
        ::close(gate[1]);
        while (::waitpid(pid, nullptr, 0) < 0 && errno == EINTR) {}
        return 1;
    }
    ::close(gate[1]);
    {
        JsonWriter ev;
        ev.begin_object();
        ev.kv("ts", started_at);
        ev.kv("event", "started");
        ev.kv("pid", static_cast<int64_t>(pid));
        ev.kv("plan", plan_file);
        ev.key("argv").begin_array();
        for (const auto& arg : argv_v->as_array()) ev.string(arg.as_string(""));
        ev.end_array();
        ev.end_object();
        events.write_line(ev);
    }

    std::set<int> seen;
    PinStats stats;
    using namespace std::chrono;
    const auto start_time = steady_clock::now();
    auto next_scan = start_time + milliseconds(30);
    auto next_qmp = next_scan;
    auto kill_at = steady_clock::time_point::max();
    bool term_sent = false;
    int status = 0;
    bool marked_running = false;
    const bool housekeeping = rule.mode == "full" && (!rule.emulator.empty() || !rule.iothread.empty());
    const auto expected_vcpus = std::count_if(rule.vcpu.begin(), rule.vcpu.end(), [](const auto& cpus) { return !cpus.empty(); });
    bool scan_threads = housekeeping || expected_vcpus > 0;

    while (true) {
        pid_t wr = ::waitpid(pid, &status, WNOHANG);
        if (wr == pid) break;
        if (wr < 0) {
            if (errno == EINTR) continue;
            std::perror("waitpid");
            status = 1 << 8;
            break;
        }
        const auto now = steady_clock::now();
        if (scan_threads && !term_sent && now >= next_scan) {
            scan_and_pin(pid, rule, seen, stats, events, true);
            scan_threads = housekeeping || stats.pinned_vcpu < expected_vcpus;
            next_scan = now + milliseconds(now - start_time < seconds(3) ? 100 : housekeeping ? 1000 : 500);
        }
        if (!marked_running && !term_sent && (qmp.empty() || now >= next_qmp)) {
            bool ready = stats.pinned_vcpu > 0;
            if (!qmp.empty()) {
                QmpClient client;
                std::string error, result;
                ready = client.connect(qmp, 250, error) && client.negotiate(error) && client.query_status(result, error);
                if (ready) {
                    const auto state = json_parse(result).at("status").as_string();
                    ready = state == "running" || state == "prelaunch" || state == "paused";
                }
                next_qmp = steady_clock::now() + milliseconds(now - start_time < seconds(1) ? 50 : 250);
            }
            if (ready) {
                if (!write_state(state_file, "running", plan, ::getpid(), pid, started_at, started_iso, plan_file, -1, -1, 0)) {
                    term_sent = true;
                    kill_at = steady_clock::now() + seconds(10);
                    ::kill(pid, SIGTERM);
                    continue;
                }
                marked_running = true;
                JsonWriter ev;
                ev.begin_object();
                ev.kv("ts", unix_time_now());
                ev.kv("event", "running");
                ev.kv("pid", static_cast<int64_t>(pid));
                ev.kv("pinned_vcpu_threads", stats.pinned_vcpu);
                ev.kv("qmp_ready", !qmp.empty());
                ev.end_object();
                events.write_line(ev);
            }
        }
        if (term_sent && now >= kill_at) {
            ::kill(pid, SIGKILL);
            kill_at = steady_clock::time_point::max();
        }
        auto deadline = now + seconds(30);
        if (term_sent) deadline = std::min(deadline, kill_at);
        else {
            if (scan_threads) deadline = std::min(deadline, next_scan);
            if (!marked_running && !qmp.empty()) {
                deadline = std::min(deadline, next_qmp);
            }
        }
        const auto delay = std::max<int64_t>(0, ceil<milliseconds>(deadline - steady_clock::now()).count());
        const timespec timeout{delay / 1000, (delay % 1000) * 1000000};
        int received = ::sigtimedwait(&signals, nullptr, &timeout);
        if (received < 0 && errno != EAGAIN && errno != EINTR) {
            sigset_t pending;
            if (!term_sent && ::sigpending(&pending) == 0) {
                for (int signal : {SIGTERM, SIGINT, SIGHUP}) {
                    if (::sigismember(&pending, signal) == 1) received = signal;
                }
            }
            if (received < 0) ::usleep(40000);
        }
        if (!term_sent && (received == SIGTERM || received == SIGINT || received == SIGHUP)) {
            term_sent = true;
            kill_at = steady_clock::now() + seconds(10);
            ::kill(pid, SIGTERM);
            JsonWriter ev;
            ev.begin_object();
            ev.kv("ts", unix_time_now());
            ev.kv("event", "signal");
            ev.kv("signal", received);
            ev.end_object();
            events.write_line(ev);
            write_state(state_file, "stopping", plan, ::getpid(), pid, started_at, started_iso, plan_file, -1, -1, 0);
        }
    }

    int exit_code = -1;
    int term_sig = -1;
    if (WIFEXITED(status)) exit_code = WEXITSTATUS(status);
    if (WIFSIGNALED(status)) term_sig = WTERMSIG(status);
    bool normal_stop = (exit_code == 0) || (term_sent && term_sig == SIGTERM) || (term_sent && term_sig == SIGKILL);
    std::string final_status = normal_stop ? "stopped" : "crashed";
    if (exit_code == 127 && !term_sent) final_status = "crashed";
    int64_t stopped_at = unix_time_now();
    write_state(state_file, final_status, plan, ::getpid(), pid, started_at, started_iso, plan_file, exit_code, term_sig, stopped_at);
    {
        JsonWriter ev;
        ev.begin_object();
        ev.kv("ts", stopped_at);
        ev.kv("event", "exited");
        ev.kv("status", final_status);
        ev.kv("exit_code", exit_code);
        ev.kv("term_signal", term_sig);
        ev.kv("pinned_vcpu_threads", stats.pinned_vcpu);
        ev.kv("pinned_other_threads", stats.pinned_other);
        ev.end_object();
        events.write_line(ev);
    }
    struct stat socket_info {};
    if (!qmp.empty() && ::lstat(qmp.c_str(), &socket_info) == 0 && S_ISSOCK(socket_info.st_mode)) ::unlink(qmp.c_str());
    if (normal_stop) return 0;
    if (exit_code >= 0 && exit_code != 0) return exit_code;
    if (term_sig > 0) return 128 + term_sig;
    return 1;
}

} // namespace hayate
