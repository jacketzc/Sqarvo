#include "DragScrollSync.hpp"

using sqarvo::grid::DragScrollSync;

static_assert([] {
    DragScrollSync sync;
    sync.reset();
    if (!sync.request(true)) return false;

    // A final callback inside ChangeView schedules a continuation even though
    // immediate refresh is suppressed. A false return cannot schedule twice.
    const auto deferred = sync.complete(sync.sample());
    if (!deferred || sync.complete(sync.sample())) return false;
    if (!sync.can_resume(*deferred) || !sync.request(true)) return false;
    return !sync.complete(sync.sample()) && !sync.can_resume(*deferred);
}());

static_assert([] {
    DragScrollSync sync;
    sync.reset();
    if (!sync.request(true)) return false;

    // Rejection with no event still schedules a check. If the offset has
    // already settled by dispatch time, that check emits no new request.
    const auto deferred = sync.complete(sync.sample());
    return deferred && sync.can_resume(*deferred) && !sync.request(false);
}());

static_assert([] {
    DragScrollSync sync;
    sync.reset();
    if (!sync.request(true)) return false;
    const auto old = sync.complete(sync.sample());
    sync.reset();
    if (!old || sync.can_resume(*old) || !sync.request(true) || sync.complete(*old)) return false;
    const auto current = sync.complete(sync.sample());
    sync.cancel();
    return current && !sync.can_resume(*current);
}());

int main() {}
