#pragma once
// Persistent, fingerprinted cache for expensive host-probe facts.
//
// The engine binary is spawned for every CLI/TUI probe, so re-running
// `qemu-system-x86_64 --version` (~16 ms) on every invocation dominates
// startup time. The cache stores the version next to a fingerprint of the
// binary (size, mtime, inode). Any change to the binary invalidates the entry
// automatically, and callers may disable the cache with HAYATE_NO_PROBE_CACHE=1.
#include <cstdint>
#include <string>
#include <sys/types.h>
#include <vector>

namespace hayate {

struct FileFingerprint {
    int64_t size = -1;
    int64_t mtime_sec = 0;
    int64_t mtime_nsec = 0;
    uint64_t inode = 0;
    bool operator==(const FileFingerprint& o) const {
        return size == o.size && mtime_sec == o.mtime_sec &&
               mtime_nsec == o.mtime_nsec && inode == o.inode;
    }
};

/// stat(2) wrapper returning a fingerprint for cache validation.
bool file_fingerprint(const std::string& path, FileFingerprint& out);

/// Cache directory: $HAYATE_PROBE_CACHE, else $XDG_CACHE_HOME/hayate,
/// else $HOME/.cache/hayate, else /tmp/hayate-<uid>/cache.
std::string probe_cache_dir();

/// Default cache file path for a command name (e.g. "qemu-version").
std::string probe_cache_file(const std::string& name);

/// Read a cached version line for `binary`; returns false on miss, corruption,
/// stale fingerprint or when caching is disabled.
bool read_cached_version(const std::string& cache_file, const std::string& binary,
                         const FileFingerprint& fp, std::string& version_out);

/// Write a version line atomically; best-effort (returns false on I/O error).
bool write_cached_version(const std::string& cache_file, const std::string& binary,
                          const FileFingerprint& fp, const std::string& version);

/// Cached `binary <args...>` first output line. Uses the persistent cache when
/// `cache_file` is non-empty and $HAYATE_NO_PROBE_CACHE is unset; on a miss it
/// runs the command directly (no shell) and stores the result when rc == 0.
std::string cached_command_line(const std::string& binary,
                                const std::vector<std::string>& args,
                                const std::string& cache_file);

/// Convenience wrapper for `<qemu_path> --version` backed by the default cache.
std::string probe_qemu_version(const std::string& qemu_path);

} // namespace hayate
