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
    if (snapshot.state == State::Active || snapshot.state == State::Failed) {
        const auto request = state.start(Action::ReadSummary, {});
        check(request && state.settle(request->ticket, session, Outcome::Confirmed, snapshot),
              "summary settles");
    } else {
        const auto request = state.start(Action::ReadContext, {});
        check(request && state.settleContext(request->ticket, session, Outcome::Confirmed,
                                             snapshot.state == State::NativeOpen, snapshot.catalog),
              "context settles");
    }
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
    const LocalWork cursor{.activeCursor = true};
    check(state.closeGuard(cursor) == CloseGuard::CloseCursor && !state.canRebind(cursor),
          "idle close and rebind require cursor cleanup");
    check(state.closeGuard({}) == CloseGuard::Allow, "cleanup releases close guard");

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

void readback()
{
    TransactionState state;
    check(state.bind("c", "s", {true, true, {Isolation::Default}}), "bind for readback");
    observe(state, "s", {State::NativeOpen, {}, "actual"});
    const auto empty = state.start(Action::ReadSummary, {});
    check(empty && state.settle(empty->ticket, "s", Outcome::Confirmed),
          "summary has no managed transaction");
    check(state.snapshot().state == State::NativeOpen, "summary cannot close a native transaction");
    observe(state, "s", {State::Idle, {}, "actual"});
    const auto begin = state.start(Action::Begin, {});
    check(begin && state.settle(begin->ticket, "s", Outcome::Confirmed,
                                {State::Active, "tx", {}, Isolation::Default, true}), "begin settles");
    for (const auto managed : {State::Active, State::Failed}) {
        observe(state, "s", {managed, "tx", {}, Isolation::Default, true});
        observe(state, "s", {State::NativeOpen, {}, "actual"});
        check(state.snapshot().state == managed && state.snapshot().transactionId == "tx" &&
              state.snapshot().readOnly && !state.observationUncertain(),
              "physical true retains managed evidence");
        check(state.closeGuard({.activeCursor = true}) == CloseGuard::Rollback,
              "cursor does not hide the transaction guard");
        check(state.closeGuard({.dirty = true, .activeCursor = true,
                                .draftEvidence = state.evidence()}) == CloseGuard::ReviewDraft,
              "cursor does not hide the draft guard");
        for (const auto physical : {std::optional<bool>{false}, std::optional<bool>{}}) {
            const auto context = state.start(Action::ReadContext, {});
            check(context && !state.settle(context->ticket, "s", Outcome::Confirmed,
                                          {State::Idle}), "wrong receipt source rejected");
            check(state.settleContext(context->ticket, "s", Outcome::Confirmed, physical, "actual"),
                  "conflicting or absent physical observation received");
            check(state.observationUncertain() && state.snapshot().transactionId == "tx" &&
                  state.snapshot().state == managed && !state.start(Action::Begin, {}) &&
                  !state.start(Action::Commit, {}) && !state.start(Action::Rollback, {}) &&
                  state.closeGuard({}) == CloseGuard::ResolveTransaction && !state.canRebind({}),
                  "unresolved physical observation retains evidence and blocks mutations");
            for (int repeat = 0; repeat < 2; ++repeat) {
                observe(state, "s", {managed, "tx", {}, Isolation::Default, true});
                check(state.observationUncertain() && !state.start(Action::Rollback, {}),
                      "repeated managed summaries alone cannot unlock rollback");
            }
            observe(state, "s", {State::NativeOpen, {}, "actual"});
            check(!state.observationUncertain(), "fresh matching physical read reconciles evidence");
        }
        const auto missing = state.start(Action::ReadSummary, {});
        check(missing && state.settle(missing->ticket, "s", Outcome::Confirmed),
              "empty managed summary received");
        check(state.observationUncertain() && state.snapshot().transactionId == "tx",
              "missing summary evidence cannot settle known transaction");
        observe(state, "s", {State::NativeOpen, {}, "actual"});
        check(state.observationUncertain(), "empty summary conflicts with physical true");
        observe(state, "s", {managed, "tx", {}, Isolation::Default, true});
        check(!state.observationUncertain(), "fresh managed summary matches physical true");
    }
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
          !state.start(Action::ReadContext, {}), "lost receipt cannot be replayed or erased by read");
    check(state.disconnect(commit->ticket.generation), "disconnect old generation");
    check(!state.bind("c1", "s1", {}), "recovery requires fresh session");
    check(state.bind("c2", "s2", {}), "bind fresh session");
    const auto read = state.start(Action::ReadContext, {});
    check(read.has_value(), "observe new session");
    check(!state.disconnect(commit->ticket.generation), "stale disconnect ignored");
    check(!state.settle(commit->ticket, "s2", Outcome::Confirmed), "stale receipt ignored");
    check(state.settleContext(read->ticket, "s2", Outcome::Confirmed, false, {}), "new receipt accepted");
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

void idleRecoveryAndClose()
{
    for (const bool summaryFirst : {false, true}) {
        TransactionState state;
        check(state.bind("c", "s", {true, false, {Isolation::Default}}), "bind recovery session");
        observe(state, "s", {State::Active, "tx"});
        const auto emptySummary = [&] {
            const auto read = state.start(Action::ReadSummary, {});
            check(read && state.settle(read->ticket, "s", Outcome::Confirmed), "empty summary");
        };
        if (summaryFirst) {
            emptySummary();
            emptySummary();
        } else {
            observe(state, "s", {State::Idle, {}, "actual"});
            observe(state, "s", {State::Idle, {}, "actual"});
        }
        check(state.observationUncertain() && state.snapshot().transactionId == "tx",
              "repeated closure evidence from one source is insufficient");
        if (summaryFirst) {
            observe(state, "s", {State::Idle, {}, "actual"});
        } else {
            const auto missing = state.start(Action::ReadContext, {});
            check(missing && state.settleContext(missing->ticket, "s", Outcome::Confirmed,
                                                std::nullopt, "actual"), "missing physical field");
            emptySummary();
            check(state.observationUncertain(), "missing physical field invalidates prior false");
            observe(state, "s", {State::Idle, {}, "actual"});
        }
        check(state.snapshot().state == State::Idle && state.snapshot().transactionId.empty() &&
              state.snapshot().catalog == "actual" && state.canRebind({}),
              "matching closure evidence recovers idle in either order");

        const auto stale = state.start(Action::ReadContext, {});
        check(stale && state.disconnect(stale->ticket.generation), "disconnect during read");
        check(state.bind("c2", "s2", {true, false, {Isolation::Default}}), "fresh binding");
        observe(state, "s2", {State::Active, "tx2"});
        LocalWork work{.dirty = true, .activeCursor = true, .draftEvidence = state.evidence()};
        check(state.closeGuard(work) == CloseGuard::ReviewDraft, "review draft and rollback intent");
        work.dirty = false;
        check(state.closeGuard(work) == CloseGuard::Rollback && !state.start(Action::Rollback, work),
              "confirmed intent still requires cursor cleanup");
        work.activeCursor = false;
        const auto rollback = state.start(Action::Rollback, work);
        check(rollback && state.closeGuard(work) == CloseGuard::Wait, "dispatch after cursor cleanup");
        check(!state.settleContext(stale->ticket, "s2", Outcome::Confirmed, false, {}),
              "late read cannot affect the new binding or rollback");
        check(state.settle(rollback->ticket, "s2", Outcome::Confirmed) &&
              state.closeGuard(work) == CloseGuard::Allow, "recheck after rollback receipt");
    }
}

} // namespace

int main()
{
    lifecycle();
    readback();
    idleRecoveryAndClose();
    reconnect();
}
