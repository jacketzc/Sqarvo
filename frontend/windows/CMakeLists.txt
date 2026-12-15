cmake_minimum_required(VERSION 3.25)
set(CMAKE_MSVC_DEBUG_INFORMATION_FORMAT "$<$<CONFIG:Debug,RelWithDebInfo>:Embedded>")
# CTest loads the selected triplet's DLLs directly.
set(VCPKG_APPLOCAL_DEPS OFF)
project(SqarvoWindowsRpc LANGUAGES CXX)

find_package(Protobuf CONFIG REQUIRED)
find_package(gRPC CONFIG REQUIRED)

set(proto_root "${CMAKE_CURRENT_SOURCE_DIR}/../../proto")
set(generated_dir "${CMAKE_CURRENT_BINARY_DIR}/generated")
file(GLOB_RECURSE protos CONFIGURE_DEPENDS RELATIVE "${proto_root}" "${proto_root}/*.proto")
foreach(proto IN LISTS protos)
    string(REGEX REPLACE "\\.proto$" "" stem "${proto}")
    list(APPEND proto_inputs "${proto_root}/${proto}")
    list(APPEND generated "${generated_dir}/${stem}.pb.cc" "${generated_dir}/${stem}.pb.h")
    if(proto MATCHES "^services/")
        list(APPEND services "${proto}")
        list(APPEND generated "${generated_dir}/${stem}.grpc.pb.cc" "${generated_dir}/${stem}.grpc.pb.h")
    endif()
endforeach()

add_custom_command(
    OUTPUT ${generated}
    COMMAND ${CMAKE_COMMAND} -E make_directory "${generated_dir}"
    COMMAND protobuf::protoc "--proto_path=${proto_root}" "--cpp_out=${generated_dir}" ${protos}
    COMMAND protobuf::protoc "--proto_path=${proto_root}" "--grpc_out=${generated_dir}"
        "--plugin=protoc-gen-grpc=$<TARGET_FILE:gRPC::grpc_cpp_plugin>" ${services}
    DEPENDS ${proto_inputs} protobuf::protoc gRPC::grpc_cpp_plugin
    WORKING_DIRECTORY "${proto_root}"
    VERBATIM)

add_library(sqarvo_proto STATIC ${generated})
target_compile_features(sqarvo_proto PUBLIC cxx_std_20)
target_include_directories(sqarvo_proto PRIVATE "${generated_dir}")
# Match the standalone imported library for consumers with /W4 /WX.
target_include_directories(sqarvo_proto SYSTEM INTERFACE "${generated_dir}")
target_link_libraries(sqarvo_proto PUBLIC protobuf::libprotobuf gRPC::grpc++)
if(MSVC)
    target_compile_options(sqarvo_proto PRIVATE /utf-8 /bigobj)
endif()

include(CTest)
enable_testing()
add_executable(sqarvo_rpc_contract_test Rpc/contract_test.cpp)
target_link_libraries(sqarvo_rpc_contract_test PRIVATE sqarvo_proto)
add_test(NAME windows_rpc_contract COMMAND sqarvo_rpc_contract_test)
if(WIN32 AND VCPKG_INSTALLED_DIR)
    set(triplet_dir "${VCPKG_INSTALLED_DIR}/${VCPKG_TARGET_TRIPLET}")
    set(SQARVO_RPC_TEST_ENV "PATH=path_list_prepend:${triplet_dir}/$<$<CONFIG:Debug>:debug/>bin")
    set_tests_properties(windows_rpc_contract PROPERTIES ENVIRONMENT_MODIFICATION "${SQARVO_RPC_TEST_ENV}")
endif()

add_subdirectory(Rpc/Client)
add_subdirectory(Rpc/Endpoint)
add_subdirectory(Rpc/Process)
add_subdirectory(Rpc/Companion)
add_subdirectory(Rpc/Query)
