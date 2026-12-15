#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <vector>

namespace sqarvo::transaction {

enum class Isolation { Default, ReadUncommitted, ReadCommitted, RepeatableRead, Serializable, Snapshot };
enum class State { Unobserved, Idle, NativeOpen, Active, Failed, OutcomeUnknown };
enum class Action { ReadContext, ReadSummary, Begin, Commit, Rollback };
enum class CloseGuard { Allow, Wait, ConfirmDiscard, ReviewDraft, ResolveTransaction, Rollback, CloseCursor };

struct Capabilities {
    bool transactions{}; // ConnectResponse.capabilities contains "transactions".
    bool readOnlyOption{};
    std::vector<Isolation> isolationLevels;
};

struct LocalWork {
    bool dirty{};
    bool unconfirmedInput{};
    bool busy{};
    bool activeCursor{};
    bool writeOutcomeUnknown{};
    // Evidence revision at which the draft's object and rows were last verified.
    std::uint64_t draftEvidence{};
};

struct Ticket {
    std::uint64_t generation{};
    std::uint64_t request{};
    bool operator==(const Ticket&) const = default;
};

struct Request {
    Ticket ticket;
    Action action;
    std::string sessionId;
    std::string transactionId;
    Isolation isolation;
    bool readOnly;
};

// Current state and retained managed transaction evidence. Check
// observationUncertain() before treating this snapshot as current.
struct Snapshot {
    State state{State::Unobserved};
    std::string transactionId;
    std::string catalog; // Actual default_catalog, including an empty value.
    Isolation isolation{Isolation::Default};
    bool readOnly{};
};

enum class Outcome { Confirmed, Rejected, Unknown };

// One instance per independent tab session owner. Serialize all calls on that owner.
// Deliver completions only to the originating live instance.
// While observationUncertain(), serialize recovery reads against all writes,
// including SQL dispatched outside this model.
class TransactionState {
public:
    TransactionState() = default;
    TransactionState(const TransactionState&) = delete;
    TransactionState& operator=(const TransactionState&) = delete;

    // Install only an independently Connect'ed session after the old one is released.
    bool bind(std::string connectionId, std::string sessionId, Capabilities capabilities);
    bool disconnect(std::uint64_t generation);

    [[nodiscard]] std::uint64_t generation() const { return generation_; }
    [[nodiscard]] std::uint64_t evidence() const { return evidence_; }
    [[nodiscard]] const Snapshot& snapshot() const { return snapshot_; }
    [[nodiscard]] const Capabilities& capabilities() const { return capabilities_; }
    [[nodiscard]] const std::string& connectionId() const { return connectionId_; }
    [[nodiscard]] bool connected() const { return connected_; }
    [[nodiscard]] bool observationUncertain() const { return observationUncertain_; }
    [[nodiscard]] bool previousOutcomeUnknown() const { return previousOutcomeUnknown_; }
    // Confirm draft/transaction intent first. Then clear activeCursor by closing
    // the cursor and awaiting its receipt before starting any transaction action.
    // Recheck after cleanup and after settlement before disconnecting.
    [[nodiscard]] CloseGuard closeGuard(const LocalWork& work) const;
    [[nodiscard]] bool canRebind(const LocalWork& work) const;

    // Rollback is requested only after the caller confirms any draft discard.
    // Retain draft data until a confirmed rollback; revalidate rows before editing again.
    std::optional<Request> start(Action action, const LocalWork& work,
                                 Isolation isolation = Isolation::Default, bool readOnly = false);
    // Rejected means definitively no effect and unchanged state. A lost receipt is Unknown.
    // Begin and ReadSummary accept managed evidence for the matched session.
    // A confirmed ReadSummary with no transaction field uses the default snapshot.
    bool settle(Ticket ticket, const std::string& sessionId, Outcome outcome,
                Snapshot snapshot = {});
    bool settleContext(Ticket ticket, const std::string& sessionId, Outcome outcome,
                       std::optional<bool> transactionOpen, std::string catalog);

private:
    void reconcile(Snapshot snapshot);
    void updateObservation(Snapshot snapshot, bool uncertain);
    std::string connectionId_;
    std::string sessionId_;
    Capabilities capabilities_;
    Snapshot snapshot_;
    std::optional<Request> pending_;
    std::uint64_t generation_{};
    std::uint64_t request_{};
    std::uint64_t evidence_{};
    bool connected_{};
    bool observationUncertain_{};
    // Latest confirmed reads collected since entering uncertainty.
    std::optional<Snapshot> summaryEvidence_;
    std::optional<bool> physicalEvidence_;
    bool previousOutcomeUnknown_{};
};

} // namespace sqarvo::transaction
