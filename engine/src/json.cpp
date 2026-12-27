#include "json.hpp"

#include <cmath>
#include <cstdio>
#include <cstdlib>

namespace hayate {

std::string json_escape(std::string_view s) {
    std::string out;
    out.reserve(s.size() + 8);
    for (unsigned char c : s) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\b': out += "\\b"; break;
            case '\f': out += "\\f"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (c < 0x20) {
                    char buf[8];
                    std::snprintf(buf, sizeof buf, "\\u%04x", c);
                    out += buf;
                } else {
                    out.push_back(static_cast<char>(c));
                }
        }
    }
    return out;
}

void JsonWriter::append_escaped(std::string& out, std::string_view s) {
    out += json_escape(s);
}

void JsonWriter::pre_value() {
    if (stack_.empty()) {
        if (root_written_) throw JsonError("JSON root already written");
        root_written_ = true;
        return;
    }
    Frame& f = stack_.back();
    if (f.object) {
        if (!f.after_key) throw JsonError("object value without key");
        f.after_key = false;
        return;
    }
    if (!f.first) out_.push_back(',');
    f.first = false;
}

void JsonWriter::separator() {
    if (stack_.empty()) throw JsonError("no container");
    Frame& f = stack_.back();
    if (!f.object) throw JsonError("key in array");
    if (f.after_key) throw JsonError("duplicate key without value");
    if (!f.first) out_.push_back(',');
    f.first = false;
}

JsonWriter& JsonWriter::begin_object() {
    pre_value();
    stack_.push_back({true, true, false});
    out_.push_back('{');
    return *this;
}
JsonWriter& JsonWriter::end_object() {
    if (stack_.empty() || !stack_.back().object) throw JsonError("end_object mismatch");
    if (stack_.back().after_key) throw JsonError("object ends after key");
    stack_.pop_back();
    out_.push_back('}');
    return *this;
}
JsonWriter& JsonWriter::begin_array() {
    pre_value();
    stack_.push_back({false, true, false});
    out_.push_back('[');
    return *this;
}
JsonWriter& JsonWriter::end_array() {
    if (stack_.empty() || stack_.back().object) throw JsonError("end_array mismatch");
    stack_.pop_back();
    out_.push_back(']');
    return *this;
}
JsonWriter& JsonWriter::key(std::string_view k) {
    separator();
    out_.push_back('"');
    append_escaped(out_, k);
    out_ += "\":";
    stack_.back().after_key = true;
    return *this;
}
JsonWriter& JsonWriter::string(std::string_view v) {
    pre_value();
    out_.push_back('"');
    append_escaped(out_, v);
    out_.push_back('"');
    return *this;
}
JsonWriter& JsonWriter::number(int64_t v) {
    pre_value();
    out_ += std::to_string(v);
    return *this;
}
JsonWriter& JsonWriter::number(uint64_t v) {
    pre_value();
    out_ += std::to_string(v);
    return *this;
}
JsonWriter& JsonWriter::number(double v) {
    pre_value();
    if (!std::isfinite(v)) { out_ += "null"; return *this; }
    char buf[64];
    std::snprintf(buf, sizeof buf, "%.6g", v);
    out_ += buf;
    return *this;
}
JsonWriter& JsonWriter::boolean(bool v) {
    pre_value();
    out_ += v ? "true" : "false";
    return *this;
}
JsonWriter& JsonWriter::null() {
    pre_value();
    out_ += "null";
    return *this;
}
JsonWriter& JsonWriter::raw(std::string_view v) {
    pre_value();
    out_.append(v.data(), v.size());
    return *this;
}

bool JsonValue::as_bool(bool def) const {
    if (auto p = std::get_if<bool>(&v)) return *p;
    return def;
}
int64_t JsonValue::as_int(int64_t def) const {
    if (auto p = std::get_if<int64_t>(&v)) return *p;
    if (auto d = std::get_if<double>(&v)) return static_cast<int64_t>(*d);
    if (auto b = std::get_if<bool>(&v)) return *b ? 1 : 0;
    return def;
}
double JsonValue::as_double(double def) const {
    if (auto d = std::get_if<double>(&v)) return *d;
    if (auto p = std::get_if<int64_t>(&v)) return static_cast<double>(*p);
    return def;
}
const std::string& JsonValue::as_string() const {
    if (auto p = std::get_if<std::string>(&v)) return *p;
    throw JsonError("value is not a string");
}
std::string JsonValue::as_string(std::string def) const {
    if (auto p = std::get_if<std::string>(&v)) return *p;
    return def;
}
const JsonValue::Array& JsonValue::as_array() const {
    if (auto p = std::get_if<Array>(&v)) return *p;
    throw JsonError("value is not an array");
}
const JsonValue::Object& JsonValue::as_object() const {
    if (auto p = std::get_if<Object>(&v)) return *p;
    throw JsonError("value is not an object");
}
const JsonValue* JsonValue::find(std::string_view key) const {
    auto p = std::get_if<Object>(&v);
    if (!p) return nullptr;
    auto it = p->find(std::string(key));
    return it == p->end() ? nullptr : &it->second;
}
const JsonValue& JsonValue::at(std::string_view key) const {
    const JsonValue* p = find(key);
    if (!p) throw JsonError("missing key: " + std::string(key));
    return *p;
}

namespace {
struct Parser {
    std::string_view s;
    size_t i = 0;

    [[noreturn]] void fail(const std::string& msg) const {
        throw JsonError("JSON parse error at " + std::to_string(i) + ": " + msg);
    }
    void ws() {
        while (i < s.size() && (s[i] == ' ' || s[i] == '\n' || s[i] == '\r' || s[i] == '\t')) ++i;
    }
    char peek() {
        ws();
        if (i >= s.size()) fail("unexpected end");
        return s[i];
    }
    [[noreturn]] void unexpected() { fail(std::string("unexpected character '") + s[i] + "'"); }
    std::string parse_string() {
        if (s[i] != '"') fail("expected string");
        ++i;
        std::string out;
        while (i < s.size()) {
            char c = s[i++];
            if (c == '"') return out;
            if (c == '\\') {
                if (i >= s.size()) fail("bad escape");
                char e = s[i++];
                switch (e) {
                    case '"': out.push_back('"'); break;
                    case '\\': out.push_back('\\'); break;
                    case '/': out.push_back('/'); break;
                    case 'b': out.push_back('\b'); break;
                    case 'f': out.push_back('\f'); break;
                    case 'n': out.push_back('\n'); break;
                    case 'r': out.push_back('\r'); break;
                    case 't': out.push_back('\t'); break;
                    case 'u': {
                        if (i + 4 > s.size()) fail("bad unicode escape");
                        unsigned cp = 0;
                        for (int k = 0; k < 4; ++k) {
                            char h = s[i++];
                            cp <<= 4;
                            if (h >= '0' && h <= '9') cp |= static_cast<unsigned>(h - '0');
                            else if (h >= 'a' && h <= 'f') cp |= static_cast<unsigned>(h - 'a' + 10);
                            else if (h >= 'A' && h <= 'F') cp |= static_cast<unsigned>(h - 'A' + 10);
                            else fail("bad unicode digit");
                        }
                        if (cp < 0x80) out.push_back(static_cast<char>(cp));
                        else if (cp < 0x800) {
                            out.push_back(static_cast<char>(0xC0 | (cp >> 6)));
                            out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
                        } else {
                            out.push_back(static_cast<char>(0xE0 | (cp >> 12)));
                            out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
                            out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
                        }
                        break;
                    }
                    default: fail("unknown escape");
                }
            } else {
                if (static_cast<unsigned char>(c) < 0x20) fail("control character in string");
                out.push_back(c);
            }
        }
        fail("unterminated string");
    }
    JsonValue parse_value() {
        char c = peek();
        if (c == '"') return JsonValue(parse_string());
        if (c == '{') {
            ++i;
            JsonValue::Object obj;
            ws();
            if (i < s.size() && s[i] == '}') { ++i; return JsonValue(std::move(obj)); }
            while (true) {
                ws();
                if (i >= s.size() || s[i] != '"') fail("expected object key");
                std::string key = parse_string();
                if (peek() != ':') fail("expected ':'");
                ++i;
                obj.emplace(std::move(key), parse_value());
                char nxt = peek();
                if (nxt == ',') { ++i; continue; }
                if (nxt == '}') { ++i; break; }
                fail("expected ',' or '}'");
            }
            return JsonValue(std::move(obj));
        }
        if (c == '[') {
            ++i;
            JsonValue::Array arr;
            ws();
            if (i < s.size() && s[i] == ']') { ++i; return JsonValue(std::move(arr)); }
            while (true) {
                arr.push_back(parse_value());
                char nxt = peek();
                if (nxt == ',') { ++i; continue; }
                if (nxt == ']') { ++i; break; }
                fail("expected ',' or ']'");
            }
            return JsonValue(std::move(arr));
        }
        if (s.compare(i, 4, "true") == 0) { i += 4; return JsonValue(true); }
        if (s.compare(i, 5, "false") == 0) { i += 5; return JsonValue(false); }
        if (s.compare(i, 4, "null") == 0) { i += 4; return JsonValue(nullptr); }
        if (c == '-' || (c >= '0' && c <= '9')) {
            size_t start = i;
            if (s[i] == '-') ++i;
            bool is_float = false;
            while (i < s.size() && ((s[i] >= '0' && s[i] <= '9'))) ++i;
            if (i < s.size() && s[i] == '.') { is_float = true; ++i; while (i < s.size() && s[i] >= '0' && s[i] <= '9') ++i; }
            if (i < s.size() && (s[i] == 'e' || s[i] == 'E')) {
                is_float = true; ++i;
                if (i < s.size() && (s[i] == '+' || s[i] == '-')) ++i;
                while (i < s.size() && s[i] >= '0' && s[i] <= '9') ++i;
            }
            std::string num(s.substr(start, i - start));
            if (is_float) return JsonValue(std::strtod(num.c_str(), nullptr));
            try {
                return JsonValue(static_cast<int64_t>(std::stoll(num)));
            } catch (...) {
                return JsonValue(std::strtod(num.c_str(), nullptr));
            }
        }
        unexpected();
    }
};
} // namespace

JsonValue json_parse(std::string_view text) {
    Parser p{text};
    JsonValue v = p.parse_value();
    p.ws();
    if (p.i != text.size()) p.fail("trailing characters");
    return v;
}

std::string JsonValue::dump() const {
    JsonWriter w;
    struct D {
        static void go(JsonWriter& w, const JsonValue& v) {
            if (v.is_null()) w.null();
            else if (v.is_bool()) w.boolean(v.as_bool());
            else if (v.is_int()) w.number(v.as_int());
            else if (std::holds_alternative<double>(v.v)) w.number(v.as_double());
            else if (v.is_string()) w.string(v.as_string());
            else if (v.is_array()) {
                w.begin_array();
                for (const auto& e : v.as_array()) go(w, e);
                w.end_array();
            } else {
                w.begin_object();
                for (const auto& [k, e] : v.as_object()) { w.key(k); go(w, e); }
                w.end_object();
            }
        }
    };
    D::go(w, *this);
    return w.take();
}

} // namespace hayate
