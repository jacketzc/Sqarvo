-- Run in a fresh session of a disposable SQL Server database.
SET NOCOUNT ON;
SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)) AS product_version,
       DB_NAME() AS database_name, @@SPID AS session_id;
CREATE TABLE #d04_transactions (id int NOT NULL PRIMARY KEY);
INSERT INTO #d04_transactions VALUES (1);
GO

-- A statement error with XACT_ABORT OFF leaves this transaction committable.
SET XACT_ABORT OFF;
BEGIN TRANSACTION;
INSERT INTO #d04_transactions VALUES (2);
BEGIN TRY
    INSERT INTO #d04_transactions VALUES (1);
    THROW 51000, 'Expected a duplicate key error', 1;
END TRY
BEGIN CATCH
    IF ERROR_NUMBER() <> 2627 OR XACT_STATE() <> 1 OR @@TRANCOUNT <> 1
        THROW;
    SELECT XACT_STATE() AS xact_state, @@TRANCOUNT AS transaction_depth;
END CATCH;
COMMIT TRANSACTION;
IF XACT_STATE() <> 0 OR @@TRANCOUNT <> 0
    THROW 51001, 'COMMIT did not end the transaction', 1;
GO

-- The same error with XACT_ABORT ON makes the transaction rollback-only inside CATCH.
SET XACT_ABORT ON;
BEGIN TRANSACTION;
INSERT INTO #d04_transactions VALUES (3);
BEGIN TRY
    INSERT INTO #d04_transactions VALUES (1);
    THROW 51002, 'Expected a duplicate key error', 1;
END TRY
BEGIN CATCH
    IF ERROR_NUMBER() <> 2627 OR XACT_STATE() <> -1 OR @@TRANCOUNT <> 1
        THROW;
    SELECT XACT_STATE() AS xact_state, @@TRANCOUNT AS transaction_depth;
    ROLLBACK TRANSACTION;
END CATCH;
IF XACT_STATE() <> 0 OR @@TRANCOUNT <> 0
    THROW 51003, 'ROLLBACK did not end the transaction', 1;
IF EXISTS (SELECT 1 FROM #d04_transactions WHERE id = 3)
    OR NOT EXISTS (SELECT 1 FROM #d04_transactions WHERE id = 2)
    THROW 51004, 'Committed and rolled-back writes do not match expectations', 1;
SELECT XACT_STATE() AS xact_state, @@TRANCOUNT AS transaction_depth;
GO
