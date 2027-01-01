cmake_minimum_required(VERSION 3.20)
project(glint-ime LANGUAGES C CXX)

find_package(Fcitx5Core 5.1.23 REQUIRED)
find_package(PkgConfig REQUIRED)
pkg_check_modules(PANEL REQUIRED IMPORTED_TARGET pangocairo wayland-client)
find_package(Fcitx5ModuleWayland REQUIRED)
find_program(WAYLAND_SCANNER wayland-scanner REQUIRED)
pkg_get_variable(PROTOCOLS wayland-protocols pkgdatadir)
set(INPUT_METHOD "${PROTOCOLS}/unstable/input-method/input-method-unstable-v1.xml")
execute_process(COMMAND "${WAYLAND_SCANNER}" client-header "${INPUT_METHOD}"
  "${CMAKE_CURRENT_BINARY_DIR}/input-method.h" COMMAND_ERROR_IS_FATAL ANY)
execute_process(COMMAND "${WAYLAND_SCANNER}" private-code "${INPUT_METHOD}"
  "${CMAKE_CURRENT_BINARY_DIR}/input-method.c" COMMAND_ERROR_IS_FATAL ANY)

set(GLINT_FFI_INCLUDE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../crates/glint-ffi/include")
if(NOT GLINT_FFI_LIB)
  set(GLINT_FFI_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../../target/debug/libglint_ffi.so")
endif()

add_library(glint-ime MODULE glint.cpp "${CMAKE_CURRENT_BINARY_DIR}/input-method.c")
target_compile_features(glint-ime PRIVATE cxx_std_20)
target_include_directories(glint-ime PRIVATE "${CMAKE_CURRENT_BINARY_DIR}" "${GLINT_FFI_INCLUDE_DIR}")
target_link_libraries(glint-ime PRIVATE Fcitx5::Core Fcitx5::Module::Wayland PkgConfig::PANEL "${GLINT_FFI_LIB}")
get_filename_component(GLINT_FFI_DIR "${GLINT_FFI_LIB}" DIRECTORY)
set_target_properties(glint-ime PROPERTIES
  PREFIX ""
  BUILD_RPATH "${GLINT_FFI_DIR}"
  INSTALL_RPATH "$ORIGIN"
)

option(GLINT_BUILD_TEST_DRIVER "Build the isolated Fcitx5 TestFrontend driver" OFF)
if(GLINT_BUILD_TEST_DRIVER)
  find_package(Fcitx5ModuleTestFrontend REQUIRED)
  add_library(glint-ime-testdriver MODULE testdriver.cpp)
  target_compile_features(glint-ime-testdriver PRIVATE cxx_std_20)
  target_link_libraries(glint-ime-testdriver PRIVATE
    Fcitx5::Core
    Fcitx5::Module::TestFrontend
  )
  target_include_directories(glint-ime-testdriver PRIVATE "${GLINT_FFI_INCLUDE_DIR}")
  set_target_properties(glint-ime-testdriver PROPERTIES
    PREFIX ""
    LIBRARY_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/test-addons"
  )
endif()

install(TARGETS glint-ime LIBRARY DESTINATION lib/fcitx5)
if(EXISTS "${GLINT_FFI_LIB}")
  install(FILES "${GLINT_FFI_LIB}" DESTINATION lib/fcitx5)
endif()
install(FILES addon.conf DESTINATION share/fcitx5/addon RENAME glint-ime.conf)
install(FILES inputmethod.conf DESTINATION share/fcitx5/inputmethod RENAME glint-ime.conf)

option(GLINT_BUILD_SETTINGS "Build the Qt settings editor" ON)
if(GLINT_BUILD_SETTINGS)
  find_package(Qt6 REQUIRED COMPONENTS Widgets DBus)
  add_executable(glint-settings settings.cpp)
  target_link_libraries(glint-settings PRIVATE Qt6::Widgets Qt6::DBus)
  set_target_properties(glint-settings PROPERTIES INSTALL_RPATH_USE_LINK_PATH TRUE)
  install(TARGETS glint-settings RUNTIME DESTINATION bin)
  install(FILES glint-settings.desktop DESTINATION share/applications)
endif()
