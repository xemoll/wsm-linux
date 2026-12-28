#pragma once

#include <chrono>
#include <cstdint>
#include <string>
#include <vector>

namespace hayate {

class QmpClient {
public:
    QmpClient() = default;
    ~QmpClient();
    QmpClient(const QmpClient&) = delete;
    QmpClient& operator=(const QmpClient&) = delete;

    bool connect(const std::string& path, int timeout_ms, std::string& err);
    bool negotiate(std::string& err);
    // Sends a raw QMP JSON command (newline-terminated) and stores the reply.
    bool command(const std::string& json, std::string& response, std::string& err);
    bool query_status(std::string& out_json, std::string& err);
    bool query_balloon(uint64_t& actual_bytes, std::string& err);
    bool set_balloon(uint64_t target_bytes, std::string& err);
    bool query_block(std::string& out_json, std::string& err);
    bool query_cpus_fast(std::string& out_json, std::string& err);
    bool screendump(const std::string& path, std::string& err);
    bool system_powerdown(std::string& err);
    bool system_reset(std::string& err);
    bool send_key(const std::vector<std::string>& keys, std::string& err);
    // Sends a send-key command with an explicit hold time in milliseconds
    // (clamped to [0, 1000]); 0 omits the field and uses QEMU's default.
    bool send_key_with_hold(const std::vector<std::string>& keys, int hold_ms, std::string& err);
    bool human_monitor_command(const std::string& cmd, std::string& out_text, std::string& err);
    bool quit(std::string& err);
    void close();
    int64_t last_roundtrip_us() const { return last_roundtrip_us_; }
    const std::string& greeting() const { return greeting_; }

private:
    int fd_ = -1;
    std::string buf_;
    std::string greeting_;
    int64_t last_roundtrip_us_ = 0;
    int timeout_ms_ = 3000;

    bool send_all(const std::string& data, std::string& err);
    bool read_line(std::string& line, std::string& err, std::chrono::steady_clock::time_point deadline);
};

// CLI entry: `hayate-engine qmp --socket <path> [--timeout ms] <status|quit|ping|execute>`
int qmp_cli(int argc, char** argv);

} // namespace hayate
