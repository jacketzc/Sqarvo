#include "DragScrollSync.hpp"

using sqarvo::grid::DragScrollSync;

static_assert([] {
    DragScrollSync sync;
    sync.reset();
    if (!sync.request() || sync.request()) return false;
    sync.complete(); // Accepted request completed at a different offset.
    if (!sync.request() || sync.request()) return false;
    sync.complete(); // A second mismatch cannot start a loop.
    if (sync.request()) return false;
    sync.reset(); // A fresh pointer sample restores the allowance.
    return sync.request();
}());

static_assert([] {
    DragScrollSync sync;
    sync.reset();
    if (!sync.request()) return false;
    sync.complete(); // Immediate rejection uses the same bounded allowance.
    if (!sync.request()) return false;
    sync.complete();
    return !sync.request();
}());

int main() {}
