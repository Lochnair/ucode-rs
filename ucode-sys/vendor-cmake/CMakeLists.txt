cmake_minimum_required(VERSION 3.13)
project(ucode_static C)

set(CMAKE_C_STANDARD 99)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_C_EXTENSIONS ON)

include(CheckFunctionExists)
include(CheckSymbolExists)
include(FindPkgConfig)

if(NOT DEFINED UCODE_SRC_DIR)
  message(FATAL_ERROR "UCODE_SRC_DIR must be set")
endif()

if(NOT DEFINED JSONC_INCLUDE_DIRS)
  pkg_check_modules(JSONC REQUIRED json-c)
endif()

set(UCODE_SOURCES
  "${UCODE_SRC_DIR}/lexer.c"
  "${UCODE_SRC_DIR}/lib.c"
  "${UCODE_SRC_DIR}/vm.c"
  "${UCODE_SRC_DIR}/chunk.c"
  "${UCODE_SRC_DIR}/vallist.c"
  "${UCODE_SRC_DIR}/compiler.c"
  "${UCODE_SRC_DIR}/source.c"
  "${UCODE_SRC_DIR}/types.c"
  "${UCODE_SRC_DIR}/program.c"
  "${UCODE_SRC_DIR}/platform.c"
)

add_library(ucode STATIC ${UCODE_SOURCES})
set_target_properties(ucode PROPERTIES POSITION_INDEPENDENT_CODE ON)

target_include_directories(ucode PUBLIC
  "${UCODE_SRC_DIR}/include"
  ${JSONC_INCLUDE_DIRS}
)

# signed overflow semantics are defined AND expected by libucode
target_compile_options(ucode PRIVATE
  -fwrapv
  -Wno-unused-parameter
)

target_compile_definitions(ucode PRIVATE
  _GNU_SOURCE
  LIB_SEARCH_PATH="./*.so\", \"./*.uc"
)

if(APPLE)
  target_compile_definitions(ucode PRIVATE BIND_8_COMPAT)
endif()

list(APPEND CMAKE_REQUIRED_INCLUDES ${JSONC_INCLUDE_DIRS})
if(DEFINED JSONC_LIBRARY_DIRS)
  list(APPEND CMAKE_REQUIRED_LINK_OPTIONS "-L${JSONC_LIBRARY_DIRS}")
endif()
list(APPEND CMAKE_REQUIRED_LIBRARIES ${JSONC_LINK_LIBRARIES})

check_symbol_exists(json_tokener_get_parse_end "json-c/json.h" HAVE_PARSE_END)
if(HAVE_PARSE_END)
  target_compile_definitions(ucode PRIVATE HAVE_PARSE_END)
endif()

check_symbol_exists(json_object_new_array_ext "json-c/json.h" HAVE_ARRAY_EXT)
if(HAVE_ARRAY_EXT)
  target_compile_definitions(ucode PRIVATE HAVE_ARRAY_EXT)
endif()

check_symbol_exists(json_object_new_uint64 "json-c/json.h" HAVE_JSON_UINT64)
if(HAVE_JSON_UINT64)
  target_compile_definitions(ucode PRIVATE HAVE_JSON_UINT64)
endif()

install(TARGETS ucode ARCHIVE DESTINATION lib)
