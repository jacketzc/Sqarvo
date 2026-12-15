#include "TransactionState.hpp"

#include <algorithm>
#include <utility>

namespace sqarvo::transaction {
namespace {

bool managed(State state)
{
    return state == State::Active || state == State::Failed;
}

} // namespace

bool TransactionState::bind(std::string connectionId, std::string sessionId, Capabilities capabilities)
{
    if (connected_ || connectionId.empty() || sessionId.empty() || sessionId == sessionId_) {
        return false;
    }
    connectionId_ = std::move(connectionId);
    sessionId_ = std::move(sessionId);
    capabilities_ = std::move(capabilities);
    snapshot_ = {};
    connected_ = true;
    ++generation_;
    ++evidence_;
    return true;
}

bool TransactionState::disconnect(std::uint64_t generation)
{
    if (!connected_ || generation != generation_) {
        return false;
    }
    previousOutcomeUnknown_ |= snapshot_.state == State::OutcomeUnknown ||
                               (pending_ && pending_->action != Action::Observe);
    pending_.reset();
    snapshot_ = {};
    capabilities_ = {};
    connected_ = false;
    ++evidence_;
    return true;
}

CloseGuard TransactionState::closeGuard(const LocalWork& work) const
{
    if (pending_ || work.busy) {
        return CloseGuard::Wait;
    }
    if (snapshot_.state == State::OutcomeUnknown || work.writeOutcomeUnknown ||
        (work.dirty && work.draftEvidence != evidence_)) {
        return CloseGuard::ConfirmDiscard;
    }
    if (work.dirty || work.unconfirmedInput) {
        return CloseGuard::ReviewDraft;
    }
    if (managed(snapshot_.state)) {
        return CloseGuard::Rollback;
    }
    if (snapshot_.state == State::NativeOpen ||
        (connected_ && snapshot_.state == State::Unobserved)) {
        return CloseGuard::ResolveTransaction;
    }
    return CloseGuard::Allow;
}

bool TransactionState::canRebind(const LocalWork& work) const
{
    return !work.activeCursor && closeGuard(work) == CloseGuard::Allow;
}

std::optional<Request> TransactionState::start(Action action, const LocalWork& work,
                                               Isolation isolation, bool readOnly)
{
    if (!connected_ || pending_ || work.busy || snapshot_.state == State::OutcomeUnknown) {
        return std::nullopt;
    }
    if (action != Action::Observe &&
        (!capabilities_.transactions || work.activeCursor || work.unconfirmedInput ||
         work.writeOutcomeUnknown)) {
        return std::nullopt;
    }
    switch (action) {
    case Action::Observe:
        break;
    case Action::Begin:
        if (snapshot_.state != State::Idle || work.dirty ||
            (readOnly && !capabilities_.readOnlyOption) ||
            std::ranges::find(capabilities_.isolationLevels, isolation) ==
                capabilities_.isolationLevels.end()) {
            return std::nullopt;
        }
        break;
    case Action::Commit:
        if (snapshot_.state != State::Active || work.dirty) {
            return std::nullopt;
        }
        break;
    case Action::Rollback:
        if (!managed(snapshot_.state)) {
            return std::nullopt;
        }
        break;
    }

    pending_ = Request{{generation_, ++request_}, action, sessionId_,
                       snapshot_.transactionId, isolation, readOnly};
    return pending_;
}

bool TransactionState::settle(Ticket ticket, const std::string& sessionId, Outcome outcome,
                              Snapshot snapshot)
{
    if (!pending_ || pending_->ticket != ticket || sessionId != sessionId_) {
        return false;
    }
    const auto action = pending_->action;
    pending_.reset();

    if (outcome == Outcome::Rejected) {
        return true;
    }

    if (action == Action::Observe) {
        if (outcome == Outcome::Unknown || snapshot.state == State::OutcomeUnknown ||
            managed(snapshot.state) == snapshot.transactionId.empty()) {
            snapshot = {};
        }
        if (snapshot.state != snapshot_.state || snapshot.catalog != snapshot_.catalog ||
            snapshot.transactionId != snapshot_.transactionId ||
            snapshot.isolation != snapshot_.isolation || snapshot.readOnly != snapshot_.readOnly) {
            ++evidence_;
        }
        snapshot_ = std::move(snapshot);
        return true;
    }

    ++evidence_;
    if (outcome == Outcome::Unknown ||
        (action == Action::Begin &&
         (snapshot.state != State::Active || snapshot.transactionId.empty()))) {
        snapshot_.state = State::OutcomeUnknown;
    } else if (action == Action::Begin) {
        // TransactionInfo carries no catalog.
        snapshot.catalog = snapshot_.catalog;
        snapshot_ = std::move(snapshot);
    } else {
        snapshot_ = Snapshot{State::Idle, {}, std::move(snapshot_.catalog)};
    }
    return true;
}

} // namespace sqarvo::transaction
