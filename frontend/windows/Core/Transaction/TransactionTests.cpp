#include "TransactionState.hpp"

#include <cstdlib>
#include <iostream>
#include <string_view>

using namespace sqarvo::transaction;

namespace {

void check(bool condition, std::string_view message)
{
    if (!condition) {
        std::cerr << message << '\n';
        std::exit(EXIT_FAILURE);
    }
}

void observe(TransactionState& state, const std::string& session, Snapshot snapshot)
{
    const auto request = state.start(Action::Observe, {});
    check(request.has_value(), "observation can start");
    check(state.settle(request->ticket, session, Outcome::Confirmed, snapshot),
          "observation settles");
}

void lifecycle()
{
    TransactionState state;
    check(state.bind("connection", "session", {true, true, {Isolation::ReadCommitted}}),
          "bind independent session");
    check(state.connectionId() == "connection", "disconnect uses connection identity");
    check(!state.canRebind({}), "unobserved context guards rebind");
    observe(state, "session", {State::NativeOpen, {}, "actual"});
    check(!state.start(Action::Begin, {}) && !state.start(Action::Commit, {}),
          "native open state has no managed transaction ID");
    check(state.closeGuard({}) == CloseGuard::ResolveTransaction, "native close guard");
    observe(state, "session", {State::Idle, {}, "actual"});
    check(!state.start(Action::Begin, {}), "unsupported isolation filtered");

    auto request = state.start(Action::Begin, {}, Isolation::ReadCommitted, true);
    check(request && request->sessionId == "session" && request->readOnly,
          "begin targets independent session with selected options");
    check(state.closeGuard({}) == CloseGuard::Wait, "begin receipt guards close");
    check(!state.settle(request->ticket, "wrong", Outcome::Confirmed), "wrong session rejected");
    check(state.settle(request->ticket, "session", Outcome::Confirmed,
                       {State::Active, "tx", {}, Isolation::ReadCommitted, true}), "begin receipt");
    check(state.snapshot().catalog == "actual" && state.snapshot().readOnly,
          "begin preserves observed catalog and records server options");
    check(state.closeGuard({}) == CloseGuard::Rollback && !state.canRebind({}), "active guard");
    LocalWork draft{.dirty = true, .draftEvidence = state.evidence()};
    check(state.closeGuard(draft) == CloseGuard::ReviewDraft, "verified dirty draft needs review");
    check(!state.start(Action::Commit, draft), "dirty draft blocks commit");
    check(!state.start(Action::Commit, {.activeCursor = true}), "cursor blocks commit");
    request = state.start(Action::Commit, {});
    check(request && request->transactionId == "tx", "commit uses managed transaction ID");
    check(state.settle(request->ticket, "session", Outcome::Rejected), "definitive rejection");
    check(state.snapshot().state == State::Active, "rejection leaves active transaction");
    observe(state, "session", {State::Failed, "tx", "actual"});
    check(!state.start(Action::Commit, {}), "failed transaction cannot commit");
    check(!state.start(Action::Rollback, {.unconfirmedInput = true}), "pending input blocks rollback");
    request = state.start(Action::Rollback, draft);
    check(request && request->transactionId == "tx", "rollback available for failed transaction");
    const auto before = state.evidence();
    check(state.settle(request->ticket, "session", Outcome::Confirmed), "rollback receipt");
    check(state.snapshot().state == State::Idle && state.evidence() != before,
          "rollback invalidates old row evidence");
    check(state.closeGuard(draft) == CloseGuard::ConfirmDiscard, "stale draft cannot be saved");
}

void reconnect()
{
    TransactionState state;
    check(state.bind("c1", "s1", {true, false, {Isolation::Default}}), "first bind");
    observe(state, "s1", {State::Active, "tx1"});
    const LocalWork draft{.dirty = true, .draftEvidence = state.evidence()};
    const auto commit = state.start(Action::Commit, {});
    check(commit.has_value(), "commit dispatched");
    check(state.settle(commit->ticket, "s1", Outcome::Unknown), "unknown receipt recorded");
    check(state.closeGuard({}) == CloseGuard::ConfirmDiscard, "unknown outcome guards close");
    check(!state.start(Action::Commit, {}) && !state.start(Action::Rollback, {}) &&
          !state.start(Action::Observe, {}), "lost receipt cannot be replayed or erased by read");
    check(state.disconnect(commit->ticket.generation), "disconnect old generation");
    check(!state.bind("c1", "s1", {}), "recovery requires fresh session");
    check(state.bind("c2", "s2", {}), "bind fresh session");
    const auto read = state.start(Action::Observe, {});
    check(read.has_value(), "observe new session");
    check(!state.disconnect(commit->ticket.generation), "stale disconnect ignored");
    check(!state.settle(commit->ticket, "s2", Outcome::Confirmed), "stale receipt ignored");
    check(state.settle(read->ticket, "s2", Outcome::Confirmed, {State::Idle}), "new receipt accepted");
    check(state.previousOutcomeUnknown(), "new read preserves previous unknown outcome");
    check(!state.start(Action::Begin, {}), "unsupported capability filtered");
    check(state.closeGuard(draft) == CloseGuard::ConfirmDiscard, "old evidence remains stale");
    check(state.canRebind({}), "historical uncertainty does not lock a clean new session");

    TransactionState interrupted;
    check(interrupted.bind("c", "s", {true, false, {Isolation::Default}}), "interrupted bind");
    observe(interrupted, "s", {State::Idle});
    check(!interrupted.start(Action::Begin, {}, Isolation::Default, true), "read-only option filtered");
    const auto begin = interrupted.start(Action::Begin, {});
    check(begin.has_value(), "begin dispatched before disconnect");
    check(interrupted.disconnect(begin->ticket.generation), "disconnect in flight");
    check(interrupted.previousOutcomeUnknown(), "disconnect records unknown mutation");
    check(!interrupted.settle(begin->ticket, "s", Outcome::Confirmed, {State::Active, "tx"}),
          "late begin receipt cannot revive disconnected session");
}

} // namespace

int main()
{
    lifecycle();
    reconnect();
}
