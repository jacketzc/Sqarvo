cmake_minimum_required(VERSION 3.24)
project(SqarvoWindowsCompanion LANGUAGES CXX)

if(PROJECT_IS_TOP_LEVEL)
    set(SQARVO_RPC_CLIENT_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../Client" CACHE PATH "LocalClient source directory")
    set(SQARVO_PROTO_LIBRARY "" CACHE FILEPATH "Built sqarvo_proto library for this configuration")
    set(SQARVO_PROTO_INCLUDE_DIR "" CACHE PATH "Generated protobuf and gRPC header root")
    find_package(Protobuf CONFIG REQUIRED)
    find_package(gRPC CONFIG REQUIRED)
    add_library(sqarvo_proto STATIC IMPORTED)
    set_target_properties(sqarvo_proto PROPERTIES
        IMPORTED_LOCATION "${SQARVO_PROTO_LIBRARY}"
        INTERFACE_INCLUDE_DIRECTORIES "${SQARVO_PROTO_INCLUDE_DIR}"
        INTERFACE_LINK_LIBRARIES "protobuf::libprotobuf;gRPC::grpc++")
    include(CTest)
    add_subdirectory("../Process" process)
    add_subdirectory("../Endpoint" endpoint)
    add_subdirectory("${SQARVO_RPC_CLIENT_DIR}" client)
    add_subdirectory("../Query" query)
endif()

add_library(sqarvo_windows_companion STATIC companion.cpp)
target_compile_features(sqarvo_windows_companion PUBLIC cxx_std_20)
target_include_directories(sqarvo_windows_companion PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
target_link_libraries(sqarvo_windows_companion PUBLIC sqarvo_windows_query sqarvo_backend_process
    PRIVATE sqarvo_windows_endpoint)
if(MSVC)
    # The installed gRPC headers instantiate a deprecated TLS provider type.
    target_compile_options(sqarvo_windows_companion PUBLIC /utf-8 PRIVATE /W4 /WX /wd4996)
endif()

if(BUILD_TESTING)
    add_executable(companion_test companion_test.cpp)
    target_link_libraries(companion_test PRIVATE sqarvo_windows_companion sqarvo_windows_endpoint)
    add_dependencies(companion_test process_fixture)
    add_test(NAME companion_handshake COMMAND companion_test "$<TARGET_FILE_DIR:process_fixture>"
        "${CMAKE_CURRENT_BINARY_DIR}")
    set_tests_properties(companion_handshake PROPERTIES TIMEOUT 15)
    if(SQARVO_RPC_TEST_ENV)
        set_tests_properties(companion_handshake PROPERTIES ENVIRONMENT_MODIFICATION "${SQARVO_RPC_TEST_ENV}")
    endif()
endif()
