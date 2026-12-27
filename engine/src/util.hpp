#pragma once
#include <cstdint>
#include <map>
#include <string>
#include <string_view>
#include <vector>

namespace hayate {

std::string read_file(const std::string& path, bool* ok = nullptr);
bool write_file_atomic(const std::string& path, std::string_view content, std::string* err = nullptr);
bool path_exists(const std::string& path);
bool dir_exists(const std::string& path);
std::vector<std::string> list_dir(const std::string& path);
std::string read_symlink(const std::string& path);
std::vector<std::string> split(std::string_view s, char delim);
std::string trim(std::string_view s);
std::vector<int> parse_cpu_list(std::string_view text);
std::string join(const std::vector<std::string>& v, std::string_view sep);
std::string shell_capture(const std::string& cmd, int* exit_code = nullptr);
/// Run `argv` directly (no shell), capture its first output line and exit code.
/// The child's stderr is discarded; on timeout (milliseconds) it is killed and
/// `exit_code` is set to 124. Returns an empty string on spawn failure/timeout.
std::string run_capture_line(const std::vector<std::string>& argv, int* exit_code = nullptr, int timeout_ms = 2000);
bool find_in_path(const std::string& name, std::string& out_path);
bool have_tool(const std::string& name);
std::string iso_time_now();
int64_t unix_time_now();
uint64_t fnv1a64(std::string_view s);
std::string hex_str(uint64_t v, int width);
std::string fmt(const char* f, ...) __attribute__((format(printf, 1, 2)));
bool parse_i64(const std::string& s, int64_t& out);
std::string basename_of(std::string_view p);
std::string dirname_of(std::string_view p);
bool mkdir_p(const std::string& path);
void log_line(const std::string& line);

struct Args {
    std::vector<std::string> positional;
    std::map<std::string, std::vector<std::string>> opts;
    bool has(const std::string& k) const { return opts.find(k) != opts.end(); }
    std::string get(const std::string& k, const std::string& def = "") const;
    std::vector<std::string> all(const std::string& k) const;
    bool flag(const std::string& k) const;
};

Args parse_args(int argc, char** argv, int start = 1);

} // namespace hayate
