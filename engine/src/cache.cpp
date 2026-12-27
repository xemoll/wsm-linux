#include "cache.hpp"

#include "json.hpp"
#include "util.hpp"

#include <cstdlib>
#include <sys/stat.h>
#include <unistd.h>

namespace hayate {

bool file_fingerprint(const std::string& path, FileFingerprint& out) {
    struct stat st {};
    if (::stat(path.c_str(), &st) != 0) return false;
    out.size = static_cast<int64_t>(st.st_size);
    out.mtime_sec = static_cast<int64_t>(st.st_mtim.tv_sec);
    out.mtime_nsec = static_cast<int64_t>(st.st_mtim.tv_nsec);
    out.inode = static_cast<uint64_t>(st.st_ino);
    return true;
}

std::string probe_cache_dir() {
    if (const char* p = std::getenv("HAYATE_PROBE_CACHE"); p && *p) return p;
    if (const char* x = std::getenv("XDG_CACHE_HOME"); x && *x) return std::string(x) + "/hayate";
    if (const char* h = std::getenv("HOME"); h && *h) return std::string(h) + "/.cache/hayate";
    return "/tmp/hayate-" + std::to_string(static_cast<long long>(::geteuid())) + "/cache";
}

std::string probe_cache_file(const std::string& name) {
    return probe_cache_dir() + "/" + name + ".json";
}

namespace {
bool cache_disabled() {
    const char* v = std::getenv("HAYATE_NO_PROBE_CACHE");
    return v && *v && std::string(v) != "0";
}
} // namespace

bool read_cached_version(const std::string& cache_file, const std::string& binary,
                         const FileFingerprint& fp, std::string& version_out) {
    if (cache_file.empty() || cache_disabled()) return false;
    bool ok = false;
    std::string text = read_file(cache_file, &ok);
    if (!ok || text.empty()) return false;
    try {
        JsonValue v = json_parse(text);
        if (!v.is_object()) return false;
        const JsonValue* b = v.find("binary");
        const JsonValue* ver = v.find("version");
        const JsonValue* size = v.find("size");
        const JsonValue* ms = v.find("mtime_sec");
        const JsonValue* mn = v.find("mtime_nsec");
        const JsonValue* ino = v.find("inode");
        if (!b || !ver || !size || !ms || !mn || !ino) return false;
        if (!b->is_string() || !ver->is_string()) return false;
        if (!size->is_int() || !ms->is_int() || !mn->is_int() || !ino->is_int()) return false;
        if (b->as_string() != binary) return false;
        if (size->as_int() != fp.size || ms->as_int() != fp.mtime_sec ||
            mn->as_int() != fp.mtime_nsec ||
            static_cast<uint64_t>(ino->as_int()) != fp.inode) {
            return false;
        }
        const std::string& ver_s = ver->as_string();
        if (ver_s.empty()) return false;
        version_out = ver_s;
        return true;
    } catch (...) {
        return false;
    }
}

bool write_cached_version(const std::string& cache_file, const std::string& binary,
                          const FileFingerprint& fp, const std::string& version) {
    if (cache_file.empty() || version.empty() || cache_disabled()) return false;
    JsonWriter w;
    w.reserve(256);
    w.begin_object();
    w.kv("binary", binary);
    w.kv("size", fp.size);
    w.kv("mtime_sec", fp.mtime_sec);
    w.kv("mtime_nsec", fp.mtime_nsec);
    w.kv("inode", static_cast<int64_t>(fp.inode));
    w.kv("version", version);
    w.end_object();
    return write_file_atomic(cache_file, w.str() + "\n");
}

std::string cached_command_line(const std::string& binary,
                                const std::vector<std::string>& args,
                                const std::string& cache_file) {
    FileFingerprint fp;
    bool have_fp = file_fingerprint(binary, fp);
    std::string cached;
    if (have_fp && read_cached_version(cache_file, binary, fp, cached)) return cached;

    std::vector<std::string> argv;
    argv.reserve(args.size() + 1);
    argv.push_back(binary);
    for (const auto& a : args) argv.push_back(a);
    int rc = -1;
    std::string out = run_capture_line(argv, &rc, 5000);
    if (rc == 0 && !out.empty()) {
        if (have_fp) write_cached_version(cache_file, binary, fp, out);
        return out;
    }
    return {};
}

std::string probe_qemu_version(const std::string& qemu_path) {
    if (qemu_path.empty()) return {};
    return cached_command_line(qemu_path, {"--version"}, probe_cache_file("qemu-version"));
}

} // namespace hayate
