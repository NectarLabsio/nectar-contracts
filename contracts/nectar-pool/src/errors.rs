use soroban_sdk::contracterror;

/// Error codes are part of the public interface: never renumber.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    /// A configuration value is out of its allowed range.
    InvalidConfig = 1,
    /// Amount must be strictly positive.
    InvalidAmount = 2,
    /// The operation would mint or burn zero shares, or pay out zero assets.
    ZeroShares = 3,
    /// Arithmetic overflow.
    MathOverflow = 4,
    /// Deposits are paused by the guardian. Withdrawals are never paused.
    Paused = 5,
    /// The deposit would exceed the tranche cap.
    TrancheCapExceeded = 6,
    /// The deposit would exceed the per-address rolling 24h limit.
    DailyLimitExceeded = 7,
    /// A senior deposit would leave the junior tranche below `min_junior_ratio_bps` of senior.
    InsufficientJuniorCover = 8,
    /// The withdrawal is inside the post-deposit cooldown.
    CooldownActive = 9,
    /// The owner holds fewer shares than requested.
    InsufficientShares = 10,
    /// The pool does not hold enough liquid USDC to pay the withdrawal.
    Illiquid = 11,
    /// A junior withdrawal would breach `min_coverage_bps` or `min_junior_ratio_bps`.
    JuniorCoverageBreached = 12,
    /// Launch Boost needs senior depositors to credit; otherwise funds would be stranded.
    NoSeniorDepositors = 13,
    /// No protocol fees are accrued.
    NothingToClaim = 14,
    /// Oracles or the collateral's breaker config are not set.
    NotConfigured = 15,
    /// The breaker condition does not hold (trip), or still holds (clear).
    ConditionNotMet = 16,
    /// Deviation trip requested for a collateral without a DEX feed.
    NoDexFeed = 17,
    /// The collateral's breaker is tripped.
    CollateralPaused = 18,
    /// No fresh, consistent oracle price.
    OracleUnavailable = 19,
    /// Caller is neither guardian nor admin.
    Unauthorized = 20,
    /// Hold mode needs RedemptionEscrow (phase 2).
    ModeNotSupported = 21,
    LineNotFound = 22,
    /// Line creation/increase would breach capacity, junior coverage or the collateral cap.
    CapacityExceeded = 23,
    Reentrant = 24,
    /// Line closed, deactivated or expired.
    LineInactive = 25,
    /// Prepaid premium exhausted and the grace period has passed.
    PremiumExhausted = 26,
    /// Amount above per_exec_cap or the line's remaining notional.
    LineCapExceeded = 27,
    OperatorInactive = 28,
    /// The executor returned less than it was given (atomic mode requires principal back).
    NotProfitable = 29,
    /// Adapter still holds principal: recall it before switching adapters.
    AdapterInUse = 30,
    /// Supplying would leave less cash than the buffer and outstanding obligations.
    BufferBreached = 31,
}
