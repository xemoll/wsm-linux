#pragma once
#include <cstdint>
#include <map>
#include <stdexcept>
#include <string>
#include <string_view>
#include <variant>
#include <vector>

namespace hayate {

std::string json_escape(std::string_view s);

struct JsonError : std::runtime_error {
    using std::runtime_error::runtime_error;
};

class JsonWriter {
public:
    JsonWriter() = default;
    JsonWriter& begin_object();
    JsonWriter& end_object();
    JsonWriter& begin_array();
    JsonWriter& end_array();
    JsonWriter& key(std::string_view k);
    JsonWriter& string(std::string_view v);
    JsonWriter& number(int64_t v);
    JsonWriter& number(uint64_t v);
    JsonWriter& number(int v) { return number(static_cast<int64_t>(v)); }
    JsonWriter& number(double v);
    JsonWriter& boolean(bool v);
    JsonWriter& null();
    JsonWriter& raw(std::string_view v);

    JsonWriter& kv(std::string_view k, std::string_view v) { key(k); return string(v); }
    JsonWriter& kv(std::string_view k, const char* v) { key(k); return string(v); }
    JsonWriter& kv(std::string_view k, const std::string& v) { key(k); return string(v); }
    JsonWriter& kv(std::string_view k, int64_t v) { key(k); return number(v); }
    JsonWriter& kv(std::string_view k, int v) { key(k); return number(static_cast<int64_t>(v)); }
    JsonWriter& kv(std::string_view k, uint64_t v) { key(k); return number(v); }
    JsonWriter& kv(std::string_view k, double v) { key(k); return number(v); }
    JsonWriter& kv(std::string_view k, bool v) { key(k); return boolean(v); }

    const std::string& str() const { return out_; }
    std::string take() { return std::move(out_); }
    void reserve(size_t bytes) { out_.reserve(bytes); stack_.reserve(8); }

private:
    struct Frame { bool object; bool first = true; bool after_key = false; };
    std::string out_;
    std::vector<Frame> stack_;
    bool root_written_ = false;

    void pre_value();
    void separator();
    static void append_escaped(std::string& out, std::string_view s);
};

struct JsonValue {
    using Array = std::vector<JsonValue>;
    using Object = std::map<std::string, JsonValue>;
    std::variant<std::nullptr_t, bool, int64_t, double, std::string, Array, Object> v{nullptr};

    JsonValue() = default;
    JsonValue(std::nullptr_t) : v(nullptr) {}
    JsonValue(bool b) : v(b) {}
    JsonValue(int64_t i) : v(i) {}
    JsonValue(int i) : v(static_cast<int64_t>(i)) {}
    JsonValue(double d) : v(d) {}
    JsonValue(std::string s) : v(std::move(s)) {}
    JsonValue(const char* s) : v(std::string(s)) {}
    JsonValue(Array a) : v(std::move(a)) {}
    JsonValue(Object o) : v(std::move(o)) {}

    bool is_null() const { return std::holds_alternative<std::nullptr_t>(v); }
    bool is_bool() const { return std::holds_alternative<bool>(v); }
    bool is_int() const { return std::holds_alternative<int64_t>(v); }
    bool is_number() const { return is_int() || std::holds_alternative<double>(v); }
    bool is_string() const { return std::holds_alternative<std::string>(v); }
    bool is_array() const { return std::holds_alternative<Array>(v); }
    bool is_object() const { return std::holds_alternative<Object>(v); }

    bool as_bool(bool def = false) const;
    int64_t as_int(int64_t def = 0) const;
    double as_double(double def = 0) const;
    const std::string& as_string() const;
    std::string as_string(std::string def) const;
    const Array& as_array() const;
    const Object& as_object() const;
    const JsonValue* find(std::string_view key) const;
    const JsonValue& at(std::string_view key) const; // throws
    std::string dump() const;
};

JsonValue json_parse(std::string_view text);

} // namespace hayate
