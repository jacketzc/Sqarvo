cmake_minimum_required(VERSION 3.25)
if(CMAKE_SOURCE_DIR STREQUAL CMAKE_CURRENT_SOURCE_DIR)
    project(SqarvoWindowsQuery LANGUAGES CXX)
    enable_testing()
    find_package(Protobuf CONFIG REQUIRED)
    find_package(gRPC CONFIG REQUIRED)
    add_library(sqarvo_proto STATIC IMPORTED)
    set_target_properties(sqarvo_proto PROPERTIES
        IMPORTED_LOCATION "${SQARVO_PROTO_LIBRARY}"
        INTERFACE_INCLUDE_DIRECTORIES "${SQARVO_PROTO_INCLUDE}"
        INTERFACE_LINK_LIBRARIES "protobuf::libprotobuf;gRPC::grpc++")
    add_subdirectory("${SQARVO_RPC_CLIENT_SOURCE}" client EXCLUDE_FROM_ALL)
endif()

add_library(sqarvo_windows_query STATIC query.cpp)
target_compile_features(sqarvo_windows_query PUBLIC cxx_std_20)
target_include_directories(sqarvo_windows_query PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
target_link_libraries(sqarvo_windows_query PUBLIC sqarvo_rpc_client)
if(MSVC)
    target_compile_options(sqarvo_windows_query PUBLIC /utf-8)
endif()

if(CMAKE_SOURCE_DIR STREQUAL CMAKE_CURRENT_SOURCE_DIR)
    add_executable(sqarvo_query_test query_test.cpp)
    target_link_libraries(sqarvo_query_test PRIVATE sqarvo_windows_query)
    add_test(NAME query_offline COMMAND sqarvo_query_test --offline)
    set_tests_properties(query_offline PROPERTIES TIMEOUT 10)
endif()
