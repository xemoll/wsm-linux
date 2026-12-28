#include "qmp.hpp"

#include "json.hpp"
#include "keyboard.hpp"
#include "util.hpp"

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace hayate {

QmpClient::~QmpClient() { close(); }

void QmpClient::close() {
    if (fd_ >= 0) {
        ::close(fd_);
        fd_ = -1;
    }
    buf_.clear();
}

bool QmpClient::send_all(const std::string& data, std::string& err) {
    size_t off = 0;
    while (off < data.size()) {
        ssize_t n = ::send(fd_, data.data() + off, data.size() - off, MSG_NOSIGNAL);
        if (n < 0) {
            if (errno == EINTR) continue;
            err = std::string("qmp send: ") + std::strerror(errno);
            return false;
        }
        off += static_cast<size_t>(n);
    }
    return true;
}

bool QmpClient::read_line(std::string& line, std::string& err, std::chrono::steady_clock::time_point deadline) {
    for (;;) {
        const auto remaining = std::chrono::ceil<std::chrono::milliseconds>(deadline - std::chrono::steady_clock::now());
        if (remaining.count() <= 0) {
            err = "qmp read timeout";
            return false;
        }
        auto nl = buf_.find('\n');
        if (nl != std::string::npos) {
            line = buf_.substr(0, nl);
            buf_.erase(0, nl + 1);
            if (!line.empty() && line.back() == '\r') line.pop_back();
            return true;
        }
        struct pollfd pfd { fd_, POLLIN, 0 };
        int pr = ::poll(&pfd, 1, static_cast<int>(remaining.count()));
        if (pr == 0) {
            err = "qmp read timeout";
            return false;
        }
        if (pr < 0) {
            if (errno == EINTR) continue;
            err = std::string("qmp poll: ") + std::strerror(errno);
            return false;
        }
        char tmp[4096];
        ssize_t n = ::read(fd_, tmp, sizeof tmp);
        if (n == 0) {
            err = "qmp connection closed";
            return false;
        }
        if (n < 0) {
            if (errno == EINTR) continue;
            err = std::string("qmp read: ") + std::strerror(errno);
            return false;
        }
        buf_.append(tmp, static_cast<size_t>(n));
        if (buf_.size() > (8u << 20)) {
            err = "qmp response too large";
            return false;
        }
    }
}

bool QmpClient::connect(const std::string& path, int timeout_ms, std::string& err) {
    close();
    timeout_ms_ = timeout_ms > 0 ? timeout_ms : 3000;
    if (path.size() >= sizeof(sockaddr_un::sun_path)) {
        err = "qmp socket path is too long";
        return false;
    }
    fd_ = ::socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd_ < 0) {
        err = std::string("qmp socket: ") + std::strerror(errno);
        return false;
    }
    int flags = ::fcntl(fd_, F_GETFL, 0);
    ::fcntl(fd_, F_SETFL, flags | O_NONBLOCK);
    sockaddr_un addr {};
    addr.sun_family = AF_UNIX;
    std::strncpy(addr.sun_path, path.c_str(), sizeof(addr.sun_path) - 1);
    int rc = ::connect(fd_, reinterpret_cast<sockaddr*>(&addr), sizeof addr);
    if (rc != 0 && errno != EINPROGRESS) {
        err = std::string("qmp connect ") + path + ": " + std::strerror(errno);
        close();
        return false;
    }
    if (rc != 0) {
        struct pollfd pfd { fd_, POLLOUT, 0 };
        int pr = ::poll(&pfd, 1, timeout_ms_);
        if (pr == 0) {
            err = "qmp connect timeout: " + path;
            close();
            return false;
        }
        if (pr < 0) {
            err = std::string("qmp connect poll: ") + std::strerror(errno);
            close();
            return false;
        }
        int soerr = 0;
        socklen_t slen = sizeof soerr;
        ::getsockopt(fd_, SOL_SOCKET, SO_ERROR, &soerr, &slen);
        if (soerr != 0) {
            err = "qmp connect " + path + ": " + std::strerror(soerr);
            close();
            return false;
        }
    }
    ::fcntl(fd_, F_SETFL, flags & ~O_NONBLOCK);

    // Greeting
    std::string line;
    if (!read_line(line, err, std::chrono::steady_clock::now() + std::chrono::milliseconds(timeout_ms_))) {
        close();
        return false;
    }
    try {
        JsonValue g = json_parse(line);
        if (!g.find("QMP") || !g.at("QMP").is_object()) {
            err = "unexpected QMP greeting: " + line;
            close();
            return false;
        }
    } catch (const std::exception& e) {
        err = std::string("invalid QMP greeting: ") + e.what();
        close();
        return false;
    }
    greeting_ = line;
    return true;
}

bool QmpClient::command(const std::string& json, std::string& response, std::string& err) {
    auto t0 = std::chrono::steady_clock::now();
    std::string payload = json;
    payload.push_back('\n');
    if (!send_all(payload, err)) return false;
    for (;;) {
        std::string line;
        if (!read_line(line, err, t0 + std::chrono::milliseconds(timeout_ms_))) return false;
        try {
            JsonValue v = json_parse(line);
            if (v.is_object() && v.find("event") && !v.find("return") && !v.find("error")) continue; // async event
            if (v.is_object() && v.find("error")) {
                std::string desc = "unknown QMP error";
                if (const JsonValue* e = v.find("error"); e && e->is_object()) {
                    if (const JsonValue* d = e->find("desc"); d && d->is_string()) desc = d->as_string();
                    else if (const JsonValue* c = e->find("class"); c && c->is_string()) desc = c->as_string();
                }
                err = "QMP error: " + desc;
                response = line;
                return false;
            }
            if (!v.find("return")) {
                err = "QMP response has no return value";
                return false;
            }
            response = line;
            last_roundtrip_us_ = std::chrono::duration_cast<std::chrono::microseconds>(std::chrono::steady_clock::now() - t0).count();
            return true;
        } catch (const std::exception& e) {
            err = std::string("invalid QMP reply: ") + e.what();
            return false;
        }
    }
}

bool QmpClient::negotiate(std::string& err) {
    std::string resp;
    if (!command("{\"execute\":\"qmp_capabilities\"}", resp, err)) return false;
    return true;
}

bool QmpClient::query_status(std::string& out_json, std::string& err) {
    std::string resp;
    if (!command("{\"execute\":\"query-status\"}", resp, err)) return false;
    try {
        JsonValue v = json_parse(resp);
        const JsonValue* ret = v.find("return");
        if (!ret || !ret->find("status") || ret->at("status").as_string("").empty()) {
            err = "QMP response has no run state";
            return false;
        }
        out_json = ret->dump();
        return true;
    } catch (const std::exception& e) {
        err = std::string("invalid QMP response: ") + e.what();
        return false;
    }
}

bool QmpClient::query_balloon(uint64_t& actual_bytes, std::string& err) {
    std::string resp;
    if (!command("{\"execute\":\"query-balloon\"}", resp, err)) return false;
    try {
        JsonValue v = json_parse(resp);
        const JsonValue* ret = v.find("return");
        if (!ret || !ret->find("actual")) {
            err = "QMP query-balloon response missing actual";
            return false;
        }
        int64_t val = ret->find("actual")->as_int(-1);
        if (val < 0) {
            err = "QMP query-balloon returned negative value";
            return false;
        }
        actual_bytes = static_cast<uint64_t>(val);
        return true;
    } catch (const std::exception& e) {
        err = std::string("invalid QMP response: ") + e.what();
        return false;
    }
}

bool QmpClient::set_balloon(uint64_t target_bytes, std::string& err) {
    JsonWriter w;
    w.begin_object();
    w.kv("execute", "balloon");
    w.key("arguments").begin_object().kv("value", target_bytes).end_object();
    w.end_object();
    std::string resp;
    return command(w.take(), resp, err);
}

bool QmpClient::query_block(std::string& out_json, std::string& err) {
    std::string resp;
    if (!command("{\"execute\":\"query-block\"}", resp, err)) return false;
    try {
        JsonValue v = json_parse(resp);
        const JsonValue* ret = v.find("return");
        if (!ret) {
            err = "QMP query-block response has no return value";
            return false;
        }
        out_json = ret->dump();
        return true;
    } catch (const std::exception& e) {
        err = std::string("invalid QMP response: ") + e.what();
        return false;
    }
}

bool QmpClient::query_cpus_fast(std::string& out_json, std::string& err) {
    std::string resp;
    if (!command("{\"execute\":\"query-cpus-fast\"}", resp, err)) return false;
    try {
        JsonValue v = json_parse(resp);
        const JsonValue* ret = v.find("return");
        if (!ret) {
            err = "QMP query-cpus-fast response has no return value";
            return false;
        }
        out_json = ret->dump();
        return true;
    } catch (const std::exception& e) {
        err = std::string("invalid QMP response: ") + e.what();
        return false;
    }
}

bool QmpClient::screendump(const std::string& path, std::string& err) {
    if (path.empty()) {
        err = "screendump path is empty";
        return false;
    }
    JsonWriter w;
    w.begin_object();
    w.kv("execute", "screendump");
    w.key("arguments").begin_object().kv("filename", path).end_object();
    w.end_object();
    std::string resp;
    return command(w.take(), resp, err);
}

bool QmpClient::system_powerdown(std::string& err) {
    std::string resp;
    return command("{\"execute\":\"system_powerdown\"}", resp, err);
}

bool QmpClient::system_reset(std::string& err) {
    std::string resp;
    return command("{\"execute\":\"system_reset\"}", resp, err);
}

bool QmpClient::send_key(const std::vector<std::string>& keys, std::string& err) {
    return send_key_with_hold(keys, 0, err);
}

bool QmpClient::send_key_with_hold(const std::vector<std::string>& keys, int hold_ms, std::string& err) {
    if (keys.empty()) {
        err = "send_key requires at least one key";
        return false;
    }
    std::string resp;
    return command(kbd::send_key_qcodes_json(keys, hold_ms), resp, err);
}

bool QmpClient::human_monitor_command(const std::string& cmd, std::string& out_text, std::string& err) {
    JsonWriter w;
    w.begin_object();
    w.kv("execute", "human-monitor-command");
    w.key("arguments").begin_object().kv("command-line", cmd).end_object();
    w.end_object();
    std::string resp;
    if (!command(w.take(), resp, err)) return false;
    try {
        JsonValue v = json_parse(resp);
        const JsonValue* ret = v.find("return");
        if (!ret || !ret->is_string()) {
            err = "QMP human-monitor-command returned non-string";
            return false;
        }
        out_text = ret->as_string();
        return true;
    } catch (const std::exception& e) {
        err = std::string("invalid QMP response: ") + e.what();
        return false;
    }
}

bool QmpClient::quit(std::string& err) {
    std::string payload = "{\"execute\":\"quit\"}\n";
    if (!send_all(payload, err)) return false;
    std::string line;
    std::string rerr;
    if (read_line(line, rerr, std::chrono::steady_clock::now() + std::chrono::milliseconds(timeout_ms_))) {
        try {
            JsonValue v = json_parse(line);
            if (v.find("error")) {
                err = "QMP quit rejected: " + line;
                return false;
            }
        } catch (...) {
        }
    } else if (rerr == "eof" || rerr == "qmp connection closed") {
        return true;
    }
    return true;
}

int qmp_cli(int argc, char** argv) {
    Args a = parse_args(argc, argv, 2);
    std::string socket_path = a.get("socket");
    if (socket_path.empty()) {
        std::fprintf(stderr, "usage: hayate-engine qmp --socket PATH [--timeout MS] <status|pause|resume|quit|ping> | execute --json JSON\n");
        return 2;
    }
    int timeout_ms = 3000;
    int64_t tv = 0;
    if (parse_i64(a.get("timeout", "3000"), tv) && tv > 0) timeout_ms = static_cast<int>(tv);
    std::string cmd = a.positional.empty() ? "status" : a.positional[0];

    QmpClient q;
    std::string err;
    auto t0 = std::chrono::steady_clock::now();
    if (!q.connect(socket_path, timeout_ms, err)) {
        std::fprintf(stderr, "%s\n", err.c_str());
        return 4; // not ready / no VM
    }
    if (cmd == "connect") {
        std::printf("{\"ok\":true}\n");
        return 0;
    }
    if (!q.negotiate(err)) {
        std::fprintf(stderr, "%s\n", err.c_str());
        return 1;
    }
    if (cmd == "ping" || cmd == "status" || cmd == "pause" || cmd == "resume") {
        std::string status;
        if (!q.query_status(status, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        if (cmd == "pause" || cmd == "resume") {
            const auto current = [&status]() {
                const auto value = json_parse(status);
                const auto* field = value.find("status");
                return field ? field->as_string("") : std::string{};
            };
            const auto before = current();
            if (before != "running" && before != "paused") {
                std::fprintf(stderr, "cannot %s VM in QMP state '%s'\n", cmd.c_str(), before.c_str());
                return 1;
            }
            const std::string wanted = cmd == "pause" ? "paused" : "running";
            if (before != wanted) {
                std::string reply;
                const auto* request = cmd == "pause" ? R"({"execute":"stop"})" : R"({"execute":"cont"})";
                if (!q.command(request, reply, err) || !q.query_status(status, err)) {
                    std::fprintf(stderr, "%s\n", err.c_str());
                    return 1;
                }
                if (current() != wanted) {
                    std::fprintf(stderr, "QMP did not confirm %s: %s\n", cmd.c_str(), status.c_str());
                    return 1;
                }
            }
        }
        auto us = std::chrono::duration_cast<std::chrono::microseconds>(std::chrono::steady_clock::now() - t0).count();
        JsonWriter w;
        w.begin_object();
        w.kv("ok", true);
        w.kv("roundtrip_us", static_cast<int64_t>(us));
        w.key("status").raw(status);
        w.end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "quit") {
        if (!q.quit(err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        std::printf("{\"ok\":true}\n");
        return 0;
    }
    if (cmd == "powerdown") {
        if (!q.system_powerdown(err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        std::printf("{\"ok\":true,\"action\":\"system_powerdown\"}\n");
        return 0;
    }
    if (cmd == "reset") {
        if (!q.system_reset(err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        std::printf("{\"ok\":true,\"action\":\"system_reset\"}\n");
        return 0;
    }
    if (cmd == "balloon") {
        uint64_t actual = 0;
        if (!q.query_balloon(actual, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).kv("actual_bytes", actual).kv("actual_mib", actual / (1024 * 1024)).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "set-balloon") {
        int64_t mib = 0;
        if (!parse_i64(a.get("mib", "0"), mib) || mib < 128) {
            std::fprintf(stderr, "qmp set-balloon requires --mib N (>= 128)\n");
            return 2;
        }
        uint64_t target = static_cast<uint64_t>(mib) * 1024ULL * 1024ULL;
        if (!q.set_balloon(target, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).kv("target_bytes", target).kv("target_mib", mib).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "block") {
        std::string out;
        if (!q.query_block(out, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).key("devices").raw(out).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "cpus") {
        std::string out;
        if (!q.query_cpus_fast(out, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).key("cpus").raw(out).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "screendump") {
        std::string out_path = a.get("out");
        if (out_path.empty()) {
            std::fprintf(stderr, "qmp screendump requires --out PATH\n");
            return 2;
        }
        if (!q.screendump(out_path, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).kv("path", out_path).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "send-key") {
        std::string keys_raw = a.get("keys");
        std::vector<std::string> keys = split(keys_raw, ',');
        keys.erase(std::remove_if(keys.begin(), keys.end(), [](const std::string& s) { return s.empty(); }), keys.end());
        if (keys.empty()) {
            std::fprintf(stderr, "qmp send-key requires --keys k1,k2\n");
            return 2;
        }
        int hold_ms = 0;
        std::string hold_raw = a.get("hold-ms");
        if (!hold_raw.empty()) {
            int64_t hv = 0;
            if (!parse_i64(hold_raw, hv) || hv < 0 || hv > 1000) {
                std::fprintf(stderr, "qmp send-key --hold-ms must be between 0 and 1000\n");
                return 2;
            }
            hold_ms = static_cast<int>(hv);
        }
        bool sent = hold_ms > 0 ? q.send_key_with_hold(keys, hold_ms, err) : q.send_key(keys, err);
        if (!sent) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).key("keys").begin_array();
        for (const auto& k : keys) w.string(k);
        w.end_array();
        if (hold_ms > 0) w.kv("hold_ms", hold_ms);
        w.end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "hmp") {
        std::string line = a.get("command");
        if (line.empty()) {
            std::fprintf(stderr, "qmp hmp requires --command LINE\n");
            return 2;
        }
        std::string out;
        if (!q.human_monitor_command(line, out, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        JsonWriter w;
        w.begin_object().kv("ok", true).kv("output", out).end_object();
        std::printf("%s\n", w.str().c_str());
        return 0;
    }
    if (cmd == "execute") {
        std::string raw = a.get("json");
        if (raw.empty()) {
            std::fprintf(stderr, "qmp execute requires --json '<QMP command JSON>'\n");
            return 2;
        }
        std::string resp;
        if (!q.command(raw, resp, err)) {
            std::fprintf(stderr, "%s\n", err.c_str());
            return 1;
        }
        std::printf("%s\n", resp.c_str());
        return 0;
    }
    std::fprintf(stderr, "unknown qmp command: %s\n", cmd.c_str());
    return 2;
}

} // namespace hayate
