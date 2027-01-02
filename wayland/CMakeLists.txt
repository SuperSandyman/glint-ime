cmake_minimum_required(VERSION 3.20)
project(glint-wayland LANGUAGES C CXX)

find_package(PkgConfig REQUIRED)
pkg_check_modules(UI REQUIRED IMPORTED_TARGET pangocairo wayland-client xkbcommon)
pkg_get_variable(PROTOCOLS wayland-protocols pkgdatadir)
find_program(SCANNER wayland-scanner REQUIRED)
add_executable(glint-wayland main.cpp)
target_compile_features(glint-wayland PRIVATE cxx_std_20)
target_include_directories(glint-wayland PRIVATE ../crates/glint-ffi/include ${CMAKE_CURRENT_BINARY_DIR})
set(GLINT_FFI_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../target/debug/libglint_ffi.so" CACHE FILEPATH "Glint C ABI")
target_link_libraries(glint-wayland PRIVATE PkgConfig::UI "${GLINT_FFI_LIB}")

foreach(xml IN ITEMS
    "${PROTOCOLS}/unstable/input-method/input-method-unstable-v1.xml"
    "${CMAKE_CURRENT_SOURCE_DIR}/input-method-unstable-v2.xml"
    "${CMAKE_CURRENT_SOURCE_DIR}/virtual-keyboard-unstable-v1.xml")
  get_filename_component(name "${xml}" NAME_WE)
  add_custom_command(OUTPUT ${name}.h ${name}.c
    COMMAND ${SCANNER} client-header "${xml}" ${name}.h
    COMMAND ${SCANNER} private-code "${xml}" ${name}.c
    DEPENDS "${xml}")
  target_sources(glint-wayland PRIVATE ${name}.h ${name}.c)
endforeach()
install(TARGETS glint-wayland)
install(FILES "${GLINT_FFI_LIB}" DESTINATION lib)
set_target_properties(glint-wayland PROPERTIES INSTALL_RPATH "$ORIGIN/../lib")
install(FILES glint-wayland.desktop DESTINATION share/applications)
