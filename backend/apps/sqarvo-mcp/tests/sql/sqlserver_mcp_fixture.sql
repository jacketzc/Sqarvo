-- Run with stop-on-error against a disposable SQL Server instance.
CREATE DATABASE [d04_mcp_rw];
GO
CREATE DATABASE [d04_mcp_ro];
GO
USE [d04_mcp_rw];
GO
CREATE SCHEMA [mcp_a];
GO
CREATE SCHEMA [mcp_b];
GO
CREATE TABLE [mcp_a].[entries] ([id] int NOT NULL PRIMARY KEY);
CREATE TABLE [mcp_b].[entries] ([id] int NOT NULL PRIMARY KEY);
INSERT [mcp_a].[entries] VALUES (31);
INSERT [mcp_b].[entries] VALUES (32);
ALTER TABLE [mcp_b].[entries] ADD [rw_only] int NULL;
GO
USE [d04_mcp_ro];
GO
CREATE SCHEMA [mcp_a];
GO
CREATE SCHEMA [mcp_b];
GO
CREATE TABLE [mcp_a].[entries] ([id] int NOT NULL PRIMARY KEY);
CREATE TABLE [mcp_b].[entries] ([id] int NOT NULL PRIMARY KEY);
INSERT [mcp_a].[entries] VALUES (11);
INSERT [mcp_b].[entries] VALUES (22);
CREATE TABLE [mcp_a].[computed] ([id] int NOT NULL, [derived] AS ([id] + 1));
CREATE TABLE [mcp_a].[work] ([id] int NOT NULL PRIMARY KEY);
INSERT [mcp_a].[work] ([id])
SELECT TOP (4096) ROW_NUMBER() OVER (ORDER BY a.object_id, b.object_id)
FROM sys.all_objects AS a CROSS JOIN sys.all_objects AS b;
GO
USE [master];
GO
ALTER DATABASE [d04_mcp_ro] SET READ_ONLY;
GO
