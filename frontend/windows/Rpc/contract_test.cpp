#include "services/v1/metadata.pb.h"

#include <iostream>
#include <string>

namespace {
template <typename Request>
bool check_guard(int field_number) {
    Request request;
    Request decoded;
    const auto* descriptor = Request::descriptor();
    const auto* field = descriptor->FindFieldByName("require_no_transaction");
    if (!field || field->number() != field_number) {
        std::cerr << descriptor->name() << ": unexpected guard field number\n";
        return false;
    }

    std::string wire;
    if (request.require_no_transaction() ||
        !request.SerializeToString(&wire) || !wire.empty() ||
        !decoded.ParseFromString(wire) || decoded.require_no_transaction()) {
        std::cerr << descriptor->name() << ": omitted guard must decode as false\n";
        return false;
    }

    request.set_require_no_transaction(true);
    if (!request.require_no_transaction() ||
        !request.SerializeToString(&wire) ||
        !decoded.ParseFromString(wire) || !decoded.require_no_transaction()) {
        std::cerr << descriptor->name() << ": enabled guard failed to round-trip\n";
        return false;
    }
    return true;
}
}  // namespace

int main() {
    const bool list_nodes = check_guard<sqarvo::services::v1::ListNodesRequest>(5);
    const bool get_columns = check_guard<sqarvo::services::v1::GetColumnsRequest>(2);
    return list_nodes && get_columns ? 0 : 1;
}
