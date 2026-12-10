# open62541 OPC UA server for the OPC UA client driver's peer tests (engine/drivers/opcua_client/tests/open62541_peer.rs).
# Test-only. Built by build.sh against open62541 installed at a pinned, commit-checked version.
cmake_minimum_required(VERSION 3.16)
project(opencap_peer_server C)

find_package(open62541 1.4 REQUIRED)
find_package(Threads REQUIRED)

add_executable(opencap_peer_server peer_server.c)
target_link_libraries(opencap_peer_server PRIVATE open62541::open62541 Threads::Threads)
set_target_properties(opencap_peer_server PROPERTIES C_STANDARD 99)
target_compile_options(opencap_peer_server PRIVATE -Wall -Wextra -Wno-unused-parameter)
