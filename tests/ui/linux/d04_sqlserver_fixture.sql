-- Run in a new disposable Database named d04_primary or d04_peer.
IF DB_NAME() NOT IN (N'd04_primary', N'd04_peer')
    THROW 50000, 'Use only the dedicated D04 fixture databases', 1;
GO
IF DB_NAME() = N'd04_primary'
BEGIN
    EXEC(N'CREATE SCHEMA d04_first');
    EXEC(N'CREATE SCHEMA d04_second');
    EXEC(N'CREATE TABLE d04_first.d04_same (id int PRIMARY KEY, marker nvarchar(40) NOT NULL)');
    EXEC(N'CREATE TABLE d04_second.d04_same (id int PRIMARY KEY, marker nvarchar(40) NOT NULL)');
    EXEC(N'INSERT d04_first.d04_same VALUES (1, N''d04-primary'')');
    EXEC(N'INSERT d04_second.d04_same VALUES (1, N''d04-alternate'')');
    EXEC(N'CREATE VIEW d04_first.d04_native_view AS SELECT id FROM d04_first.d04_same');
END
ELSE
BEGIN
    EXEC(N'CREATE SCHEMA d04_third');
    EXEC(N'CREATE TABLE d04_third.d04_same (id int PRIMARY KEY, marker nvarchar(40) NOT NULL)');
    EXEC(N'INSERT d04_third.d04_same VALUES (1, N''d04-peer'')');
END
GO
