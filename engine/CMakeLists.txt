cmake_minimum_required(VERSION 3.20)
project(hayate-engine VERSION 0.1.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(HAYATE_NATIVE "Build with -march=native (local machines only)" OFF)
option(HAYATE_ASAN "Build with AddressSanitizer" OFF)

add_executable(hayate-engine
  src/main.cpp
  src/json.cpp
  src/util.cpp
  src/cache.cpp
  src/probe.cpp
  src/planner.cpp
  src/qmp.cpp
  src/keyboard.cpp
  src/memopt.cpp
  src/scheduler.cpp
  src/runner.cpp
  src/bench.cpp
)
target_include_directories(hayate-engine PRIVATE src)
target_compile_options(hayate-engine PRIVATE -O3 -Wall -Wextra -Wpedantic)
if(HAYATE_NATIVE)
  target_compile_options(hayate-engine PRIVATE -march=native)
endif()
if(HAYATE_ASAN)
  target_compile_options(hayate-engine PRIVATE -fsanitize=address,undefined -fno-omit-frame-pointer -g)
  target_link_options(hayate-engine PRIVATE -fsanitize=address,undefined)
endif()

install(TARGETS hayate-engine RUNTIME DESTINATION bin)

enable_testing()
add_executable(hayate-engine-tests
  tests/engine_tests.cpp
  src/json.cpp
  src/util.cpp
  src/cache.cpp
  src/probe.cpp
  src/planner.cpp
  src/qmp.cpp
  src/keyboard.cpp
  src/memopt.cpp
  src/scheduler.cpp
)
target_include_directories(hayate-engine-tests PRIVATE src)
target_compile_options(hayate-engine-tests PRIVATE -O2 -Wall -Wextra -Wpedantic)
add_test(NAME engine-tests COMMAND hayate-engine-tests)

add_executable(hayate-keyboard-tests
  tests/keyboard_tests.cpp
  src/json.cpp
  src/keyboard.cpp
)
target_include_directories(hayate-keyboard-tests PRIVATE src)
target_compile_options(hayate-keyboard-tests PRIVATE -O2 -Wall -Wextra -Wpedantic)
add_test(NAME keyboard-tests COMMAND hayate-keyboard-tests)
