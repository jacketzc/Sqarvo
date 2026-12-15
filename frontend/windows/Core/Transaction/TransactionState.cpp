#include "TransactionState.hpp"

#include <algorithm>
#include <utility>

namespace sqarvo::transaction {
namespace {

bool managed(State state)
{
    return state == State::Active || state == State::Failed;
}

bool observation(Action action)
{
    return action == Action::ReadContext || action == Action::ReadSummary;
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
    observationUncertain_ = false;
    summaryEvidence_.reset();
    physicalEvidence_.reset();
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
                               (observationUncertain_ && managed(snapshot_.state)) ||
                               (pending_ && !observation(pending_->action));
    pending_.reset();
    snapshot_ = {};
    capabilities_ = {};
    connected_ = false;
    observationUncertain_ = false;
    summaryEvidence_.reset();
    physicalEvidence_.reset();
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
    if (observationUncertain_ || snapshot_.state == State::NativeOpen ||
        (connected_ && snapshot_.state == State::Unobserved)) {
        return CloseGuard::ResolveTransaction;
    }
    if (managed(snapshot_.state)) {
        return CloseGuard::Rollback;
    }
    return work.activeCursor ? CloseGuard::CloseCursor : CloseGuard::Allow;
}

bool TransactionState::canRebind(const LocalWork& work) const
{
    return closeGuard(work) == CloseGuard::Allow;
}

std::optional<Request> TransactionState::start(Action action, const LocalWork& work,
                                               Isolation isolation, bool readOnly)
{
    if (!connected_ || pending_ || work.busy || snapshot_.state == State::OutcomeUnknown) {
        return std::nullopt;
    }
    if (!observation(action) &&
        (observationUncertain_ || !capabilities_.transactions || work.activeCursor ||
         work.unconfirmedInput || work.writeOutcomeUnknown)) {
        return std::nullopt;
    }
    switch (action) {
    case Action::ReadContext:
    case Action::ReadSummary:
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
    if (!observation(action)) {
        summaryEvidence_.reset();
        physicalEvidence_.reset();
    }
    return pending_;
}

bool TransactionState::settle(Ticket ticket, const std::string& sessionId, Outcome outcome,
                              Snapshot snapshot)
{
    if (!pending_ || pending_->ticket != ticket || sessionId != sessionId_ ||
        pending_->action == Action::ReadContext) {
        return false;
    }
    const auto action = pending_->action;
    pending_.reset();

    if (action == Action::ReadSummary) {
        const bool present = managed(snapshot.state) && !snapshot.transactionId.empty();
        const bool empty = snapshot.state == State::Unobserved && snapshot.transactionId.empty();
        if (outcome == Outcome::Confirmed && present && !observationUncertain_) {
            snapshot.catalog = snapshot_.catalog;
            updateObservation(std::move(snapshot), false);
        } else if (observationUncertain_ || outcome != Outcome::Confirmed || !empty ||
                   managed(snapshot_.state)) {
            summaryEvidence_.reset();
            if (outcome == Outcome::Confirmed && (present || empty)) {
                summaryEvidence_ = std::move(snapshot);
            }
            reconcile(snapshot_);
        }
        return true;
    }

    if (outcome == Outcome::Rejected) {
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

bool TransactionState::settleContext(Ticket ticket, const std::string& sessionId, Outcome outcome,
                                     std::optional<bool> transactionOpen, std::string catalog)
{
    if (!pending_ || pending_->ticket != ticket || sessionId != sessionId_ ||
        pending_->action != Action::ReadContext) {
        return false;
    }
    pending_.reset();
    auto snapshot = snapshot_;
    const bool observed = outcome == Outcome::Confirmed && transactionOpen.has_value();
    if (outcome == Outcome::Confirmed) {
        snapshot.catalog = std::move(catalog);
    }
    if (observationUncertain_ ||
        (managed(snapshot.state) && (!observed || !transactionOpen.value_or(false)))) {
        physicalEvidence_ = observed ? transactionOpen : std::nullopt;
        reconcile(std::move(snapshot));
    } else {
        if (observed && !managed(snapshot.state)) {
            snapshot.state = *transactionOpen ? State::NativeOpen : State::Idle;
        }
        updateObservation(std::move(snapshot), !observed);
    }
    return true;
}

void TransactionState::reconcile(Snapshot snapshot)
{
    if (!summaryEvidence_ || !physicalEvidence_ ||
        managed(summaryEvidence_->state) != *physicalEvidence_) {
        updateObservation(std::move(snapshot), true);
        return;
    }
    auto confirmed = std::move(*summaryEvidence_);
    confirmed.catalog = std::move(snapshot.catalog);
    if (!*physicalEvidence_) {
        confirmed.state = State::Idle;
    }
    summaryEvidence_.reset();
    physicalEvidence_.reset();
    updateObservation(std::move(confirmed), false);
}

void TransactionState::updateObservation(Snapshot snapshot, bool uncertain)
{
    if (uncertain != observationUncertain_ || snapshot.state != snapshot_.state ||
        snapshot.catalog != snapshot_.catalog || snapshot.transactionId != snapshot_.transactionId ||
        snapshot.isolation != snapshot_.isolation || snapshot.readOnly != snapshot_.readOnly) {
        ++evidence_;
    }
    snapshot_ = std::move(snapshot);
    observationUncertain_ = uncertain;
}

} // namespace sqarvo::transaction
