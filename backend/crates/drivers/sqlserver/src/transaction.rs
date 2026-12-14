//! SQL Server 物理会话的事务观测。

use std::num::NonZeroU32;

use sqarvo_common::{Error, Result};

/// 在请求已结算的同一物理连接上读取事务可提交性和嵌套深度。
pub const OBSERVE_SQL: &str = "SELECT XACT_STATE() AS xact_state, @@TRANCOUNT AS transaction_depth";

/// SQL Server 对当前事务的观测。读取失败时，调用方必须保留结果未知的语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionState {
    /// SQL Server 确认当前会话没有打开的用户事务。
    Inactive,
    /// 当前事务仍可提交。
    Committable {
        /// SQL Server 的事务嵌套深度。一次 `COMMIT` 只在深度为 1 时结束整个事务。
        depth: NonZeroU32,
    },
    /// SQL Server 拒绝提交，必须完整回滚。
    RollbackOnly {
        /// SQL Server 的事务嵌套深度。
        depth: NonZeroU32,
    },
}

impl TransactionState {
    #[cfg(feature = "odbc18")]
    pub(super) fn from_odbc_observation(xact_state: i16, transaction_depth: i32) -> Result<Self> {
        // ODBC autocommit SELECT can itself be committable. A positive state
        // with zero user transaction depth does not outlive the control query.
        let state = if (xact_state, transaction_depth) == (1, 0) {
            0
        } else {
            xact_state
        };
        Self::from_observation(state, transaction_depth)
    }

    /// 解读同一行的 `XACT_STATE()` 和 `@@TRANCOUNT`，拒绝矛盾或未知的观测。
    pub fn from_observation(xact_state: i16, transaction_depth: i32) -> Result<Self> {
        let depth = u32::try_from(transaction_depth)
            .ok()
            .and_then(NonZeroU32::new);
        match (xact_state, transaction_depth, depth) {
            (0, 0, _) => Ok(Self::Inactive),
            (1, _, Some(depth)) => Ok(Self::Committable { depth }),
            (-1, _, Some(depth)) => Ok(Self::RollbackOnly { depth }),
            _ => Err(Error::internal(
                "SQL Server returned an inconsistent transaction state",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqarvo_common::ErrorCode;

    #[test]
    fn distinguishes_ended_committable_and_doomed_transactions() {
        let two = NonZeroU32::new(2).unwrap();
        assert_eq!(
            TransactionState::from_observation(0, 0).unwrap(),
            TransactionState::Inactive
        );
        assert_eq!(
            TransactionState::from_observation(1, 2).unwrap(),
            TransactionState::Committable { depth: two }
        );
        assert_eq!(
            TransactionState::from_observation(-1, 2).unwrap(),
            TransactionState::RollbackOnly { depth: two }
        );
    }

    #[test]
    fn rejects_states_that_cannot_prove_a_transaction_outcome() {
        for (state, depth) in [(0, 1), (0, -1), (-1, 0), (1, 0), (1, -2), (2, 1)] {
            let error = TransactionState::from_observation(state, depth).unwrap_err();
            assert_eq!(error.code(), ErrorCode::INTERNAL);
        }
    }
}
