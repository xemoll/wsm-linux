#include "util.hpp"

#include <algorithm>
#include <cerrno>
#include <cctype>
#include <chrono>
#include <csignal>
#include <poll.h>
#include <sys/wait.h>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fcntl.h>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <sys/stat.h>
#include <sys/types.h>
#include <unistd.h>

namespace fs = std::filesystem;

namespace hayate {

std::string read_file(const std::string& path, bool* ok) {
    std::ifstream in(path, std::ios::binary);
    if (!in) {
        if (ok) *ok = false;
        return {};
    }
    std::ostringstream ss;
    ss << in.rdbuf();
    if (ok) *ok = true;
    return ss.str();
}

bool write_file_atomic(const std::string& path, std::string_view content, std::string* err) {
    std::string dir = dirname_of(path);
    if (!dir.empty() && !mkdir_p(dir)) {
        if (err) *err = "cannot create directory " + dir + ": " + std::strerror(errno);
        return false;
    }
    std::string tmp = path + ".tmp.XXXXXX";
    int fd = ::mkostemp(tmp.data(), O_CLOEXEC);
    if (fd < 0) {
        if (err) *err = "cannot open " + tmp + ": " + std::strerror(errno);
        return false;
    }
    size_t off = 0;
    while (off < content.size()) {
        ssize_t n = ::write(fd, content.data() + off, content.size() - off);
        if (n <= 0) {
            if (n < 0 && errno == EINTR) continue;
            if (n == 0) errno = EIO;
            if (err) *err = std::string("write failed: ") + std::strerror(errno);
            ::close(fd);
            ::unlink(tmp.c_str());
            return false;
        }
        off += static_cast<size_t>(n);
    }
    int failure = ::fsync(fd) == 0 ? 0 : errno;
    if (::close(fd) != 0 && !failure) failure = errno;
    if (failure) {
        if (err) *err = std::string("file sync failed: ") + std::strerror(failure);
        ::unlink(tmp.c_str());
        return false;
    }
    if (::rename(tmp.c_str(), path.c_str()) != 0) {
        if (err) *err = std::string("rename failed: ") + std::strerror(errno);
        ::unlink(tmp.c_str());
        return false;
    }
    int parent = ::open(dir.c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (parent < 0 || ::fsync(parent) != 0) {
        if (err) *err = "published " + path + " but cannot sync directory: " + std::strerror(errno);
        if (parent >= 0) ::close(parent);
        return false;
    }
    ::close(parent);
    return true;
}

bool path_exists(const std::string& path) {
    struct stat st {};
    return ::lstat(path.c_str(), &st) == 0;
}

bool dir_exists(const std::string& path) {
    struct stat st {};
    return ::stat(path.c_str(), &st) == 0 && S_ISDIR(st.st_mode);
}

std::vector<std::string> list_dir(const std::string& path) {
    std::vector<std::string> out;
    std::error_code ec;
    for (const auto& e : fs::directory_iterator(path, fs::directory_options::skip_permission_denied, ec)) {
        out.push_back(e.path().filename().string());
    }
    std::sort(out.begin(), out.end());
    return out;
}

std::string read_symlink(const std::string& path) {
    std::error_code ec;
    auto p = fs::read_symlink(path, ec);
    return ec ? std::string() : p.string();
}

std::vector<std::string> split(std::string_view s, char delim) {
    std::vector<std::string> out;
    size_t start = 0;
    while (start <= s.size()) {
        size_t pos = s.find(delim, start);
        if (pos == std::string_view::npos) {
            out.emplace_back(s.substr(start));
            break;
        }
        out.emplace_back(s.substr(start, pos - start));
        start = pos + 1;
    }
    return out;
}

std::string trim(std::string_view s) {
    size_t a = 0, b = s.size();
    while (a < b && std::isspace(static_cast<unsigned char>(s[a]))) ++a;
    while (b > a && std::isspace(static_cast<unsigned char>(s[b - 1]))) --b;
    return std::string(s.substr(a, b - a));
}

std::vector<int> parse_cpu_list(std::string_view text) {
    std::vector<int> out;
    for (auto& part : split(trim(text), ',')) {
        if (part.empty()) continue;
        auto dash = part.find('-');
        if (dash == std::string::npos) {
            char* end = nullptr;
            long v = std::strtol(part.c_str(), &end, 10);
            if (end != part.c_str() && *end == '\0' && v >= 0) out.push_back(static_cast<int>(v));
        } else {
            long a = std::strtol(part.substr(0, dash).c_str(), nullptr, 10);
            long b = std::strtol(part.substr(dash + 1).c_str(), nullptr, 10);
            if (a <= b && b < 4096) for (long v = a; v <= b; ++v) out.push_back(static_cast<int>(v));
        }
    }
    std::sort(out.begin(), out.end());
    out.erase(std::unique(out.begin(), out.end()), out.end());
    return out;
}

std::string join(const std::vector<std::string>& v, std::string_view sep) {
    std::string out;
    for (size_t i = 0; i < v.size(); ++i) {
        if (i) out += sep;
        out += v[i];
    }
    return out;
}

std::string shell_capture(const std::string& cmd, int* exit_code) {
    FILE* p = ::popen(cmd.c_str(), "r");
    if (!p) { if (exit_code) *exit_code = -1; return {}; }
    std::string out;
    char buf[4096];
    size_t n;
    while ((n = std::fread(buf, 1, sizeof buf, p)) > 0) out.append(buf, n);
    int rc = ::pclose(p);
    if (exit_code) *exit_code = WIFEXITED(rc) ? WEXITSTATUS(rc) : -1;
    while (!out.empty() && (out.back() == '\n' || out.back() == '\r')) out.pop_back();
    return out;
}

std::string run_capture_line(const std::vector<std::string>& argv, int* exit_code, int timeout_ms) {
    if (exit_code) *exit_code = -1;
    if (argv.empty() || timeout_ms < 0) return {};
    std::vector<char*> args;
    args.reserve(argv.size() + 1);
    for (const auto& arg : argv) args.push_back(const_cast<char*>(arg.c_str()));
    args.push_back(nullptr);
    int fds[2];
    if (::pipe2(fds, O_CLOEXEC) != 0) return {};
    pid_t pid = ::fork();
    if (pid < 0) {
        ::close(fds[0]);
        ::close(fds[1]);
        return {};
    }
    if (pid == 0) {
        ::setpgid(0, 0);
        int devnull = ::open("/dev/null", O_RDWR | O_CLOEXEC);
        if (devnull >= 0) {
            ::dup2(devnull, STDIN_FILENO);
            ::dup2(devnull, STDERR_FILENO);
            if (devnull > STDERR_FILENO) ::close(devnull);
        }
        ::dup2(fds[1], STDOUT_FILENO);
        ::close(fds[0]);
        ::close(fds[1]);
        ::execvp(args[0], args.data());
        ::_exit(127);
    }
    ::setpgid(pid, pid);
    ::close(fds[1]);

    std::string out;
    bool line_complete = false;
    bool timed_out = false;
    auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeout_ms);
    while (true) {
        auto now = std::chrono::steady_clock::now();
        if (now >= deadline) { timed_out = true; break; }
        int remain = static_cast<int>(std::chrono::ceil<std::chrono::milliseconds>(deadline - now).count());
        struct pollfd pfd { fds[0], POLLIN, 0 };
        int pr = ::poll(&pfd, 1, remain);
        if (pr < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (pr == 0) { timed_out = true; break; }
        char buf[4096];
        ssize_t n = ::read(fds[0], buf, sizeof buf);
        if (n > 0) {
            if (!line_complete) {
                std::string_view chunk(buf, static_cast<size_t>(n));
                auto end = chunk.find_first_of("\r\n");
                out.append(chunk.substr(0, std::min(end, 65536 - out.size())));
                line_complete = end != std::string_view::npos || out.size() == 65536;
            }
        } else if (n == 0) {
            break;
        } else if (errno != EINTR) {
            break;
        }
    }
    ::close(fds[0]);
    int status = 0;
    while (!timed_out && std::chrono::steady_clock::now() < deadline) {
        pid_t result = ::waitpid(pid, &status, WNOHANG);
        if (result == pid) {
            if (exit_code && WIFEXITED(status)) *exit_code = WEXITSTATUS(status);
            return out;
        }
        if (result < 0 && errno != EINTR) return {};
        if (result == 0) ::poll(nullptr, 0, 1);
    }
    ::kill(-pid, SIGKILL);
    ::kill(pid, SIGKILL);
    while (::waitpid(pid, &status, 0) < 0 && errno == EINTR) {}
    if (exit_code) *exit_code = 124;
    return {};
}

bool find_in_path(const std::string& name, std::string& out_path) {
    if (name.find('/') != std::string::npos) {
        if (::access(name.c_str(), X_OK) == 0) { out_path = name; return true; }
        return false;
    }
    const char* penv = std::getenv("PATH");
    std::string path = penv ? penv : "/usr/local/bin:/usr/bin:/bin";
    for (auto& dir : split(path, ':')) {
        if (dir.empty()) continue;
        std::string cand = dir + "/" + name;
        if (::access(cand.c_str(), X_OK) == 0) { out_path = cand; return true; }
    }
    return false;
}

bool have_tool(const std::string& name) {
    std::string p;
    return find_in_path(name, p);
}

std::string iso_time_now() {
    std::time_t t = std::time(nullptr);
    struct tm tmv {};
    ::gmtime_r(&t, &tmv);
    char buf[32];
    std::strftime(buf, sizeof buf, "%Y-%m-%dT%H:%M:%SZ", &tmv);
    return buf;
}

int64_t unix_time_now() { return static_cast<int64_t>(std::time(nullptr)); }

uint64_t fnv1a64(std::string_view s) {
    uint64_t h = 1469598103934665603ULL;
    for (unsigned char c : s) {
        h ^= c;
        h *= 1099511628211ULL;
    }
    return h;
}

std::string hex_str(uint64_t v, int width) {
    char buf[32];
    std::snprintf(buf, sizeof buf, "%0*llx", width, static_cast<unsigned long long>(v));
    return buf;
}

std::string fmt(const char* f, ...) {
    va_list ap;
    va_start(ap, f);
    char stackbuf[512];
    va_list ap2;
    va_copy(ap2, ap);
    int n = std::vsnprintf(stackbuf, sizeof stackbuf, f, ap);
    va_end(ap);
    if (n < 0) { va_end(ap2); return {}; }
    if (static_cast<size_t>(n) < sizeof stackbuf) { va_end(ap2); return std::string(stackbuf, static_cast<size_t>(n)); }
    std::string out(static_cast<size_t>(n) + 1, '\0');
    std::vsnprintf(out.data(), out.size(), f, ap2);
    va_end(ap2);
    out.resize(static_cast<size_t>(n));
    return out;
}

bool parse_i64(const std::string& s, int64_t& out) {
    if (s.empty()) return false;
    char* end = nullptr;
    errno = 0;
    long long v = std::strtoll(s.c_str(), &end, 10);
    if (errno != 0 || end == s.c_str() || *end != '\0') return false;
    out = static_cast<int64_t>(v);
    return true;
}

std::string basename_of(std::string_view p) {
    while (p.size() > 1 && p.back() == '/') p.remove_suffix(1);
    auto pos = p.find_last_of('/');
    return std::string(pos == std::string_view::npos ? p : p.substr(pos + 1));
}

std::string dirname_of(std::string_view p) {
    auto pos = p.find_last_of('/');
    if (pos == std::string_view::npos) return ".";
    if (pos == 0) return "/";
    return std::string(p.substr(0, pos));
}

bool mkdir_p(const std::string& path) {
    if (path.empty() || dir_exists(path)) return true;
    std::error_code ec;
    fs::create_directories(path, ec);
    return !ec || dir_exists(path);
}

void log_line(const std::string& line) {
    std::fprintf(stderr, "[hayate-engine] %s\n", line.c_str());
}

std::string Args::get(const std::string& k, const std::string& def) const {
    auto it = opts.find(k);
    if (it == opts.end() || it->second.empty()) return def;
    return it->second.back();
}

std::vector<std::string> Args::all(const std::string& k) const {
    auto it = opts.find(k);
    return it == opts.end() ? std::vector<std::string>{} : it->second;
}

bool Args::flag(const std::string& k) const {
    auto it = opts.find(k);
    if (it == opts.end() || it->second.empty()) return false;
    const std::string& v = it->second.back();
    return v.empty() || v == "1" || v == "true" || v == "yes" || v == "on";
}

Args parse_args(int argc, char** argv, int start) {
    Args a;
    for (int i = start; i < argc; ++i) {
        std::string arg = argv[i];
        if (arg.rfind("--", 0) == 0 && arg.size() > 2) {
            std::string key, val;
            bool has_val = false;
            auto eq = arg.find('=');
            if (eq != std::string::npos) {
                key = arg.substr(2, eq - 2);
                val = arg.substr(eq + 1);
                has_val = true;
            } else {
                key = arg.substr(2);
                if (i + 1 < argc && std::string_view(argv[i + 1]).rfind("--", 0) != 0) {
                    val = argv[++i];
                    has_val = true;
                }
            }
            if (!has_val) val = "1";
            a.opts[key].push_back(val);
        } else {
            a.positional.push_back(arg);
        }
    }
    return a;
}

} // namespace hayate
