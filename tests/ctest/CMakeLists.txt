# CTest entry point for coreland regressions.
#
#   cmake -S tests/ctest -B build/ctest -DCORELAND_ENABLE_QEMU=ON
#   ctest --test-dir build/ctest --output-on-failure
#
# Tests:
#   coreland_host         host unit tests + 3 bare-metal workspace builds +
#                         manifest v3 / service.ncl-vs-meta / ELF entry checks
#                         (scripts/test.sh)
#   coreland_qemu         real kernel + init + services in QEMU/KVM: CAPCHECK_OK
#                         (multi-frame displayd arena, disk rootfs read through
#                         fs-image -> store), BIGSVC_OK (tests/run_qemu.sh)
#
# QEMU test needs /dev/kvm locally or KVM_HOST=kubectl:<ns>:<pod> pointing at a
# KVM-capable pod. It is enabled automatically when either is available, or
# explicitly with -DCORELAND_ENABLE_QEMU=ON.
cmake_minimum_required(VERSION 3.20)
project(coreland_ctest NONE)

enable_testing()
find_program(BASH_PROGRAM bash REQUIRED)

get_filename_component(CORELAND_ROOT "${CMAKE_CURRENT_LIST_DIR}/../.." ABSOLUTE)
if(NOT DEFINED CORELAND_ENABLE_QEMU)
  if(EXISTS "/dev/kvm" OR DEFINED ENV{KVM_HOST})
    set(CORELAND_ENABLE_QEMU ON)
  else()
    set(CORELAND_ENABLE_QEMU OFF)
  endif()
endif()

add_test(
  NAME coreland_host
  COMMAND "${BASH_PROGRAM}" "${CORELAND_ROOT}/scripts/test.sh"
  WORKING_DIRECTORY "${CORELAND_ROOT}"
)
set_tests_properties(coreland_host PROPERTIES
  TIMEOUT 1800
  LABELS "host;manifest;unit;build"
  PASS_REGULAR_EXPRESSION "SERVERS_TESTS_PASS"
)

if(CORELAND_ENABLE_QEMU)
  add_test(
    NAME coreland_qemu
    COMMAND "${BASH_PROGRAM}" "${CORELAND_ROOT}/tests/run_qemu.sh"
    WORKING_DIRECTORY "${CORELAND_ROOT}"
  )
  set_tests_properties(coreland_qemu PROPERTIES
    TIMEOUT 900
    LABELS "qemu;integration"
    PASS_REGULAR_EXPRESSION "QEMU_INTEGRATION_PASS"
    ENVIRONMENT "EASY_KERNEL=${CORELAND_ROOT}/../easy-os-kernel;QEMU_TIMEOUT=30"
  )
endif()
