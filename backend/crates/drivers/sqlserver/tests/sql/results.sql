-- Drain using a small reader batch; n should be strictly increasing from 1 to 100000.
SET NOCOUNT ON;
WITH digits(n) AS (SELECT n FROM (VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)) AS d(n))
SELECT 1 + a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n AS n
FROM digits AS a CROSS JOIN digits AS b CROSS JOIN digits AS c
CROSS JOIN digits AS d CROSS JOIN digits AS e
ORDER BY n;

-- A second result set within the same native batch, with values that expose lossy decoding.
SELECT CAST('a3e69126-6bc4-4d9e-b7fc-e99cb4af782a' AS uniqueidentifier) AS guid,
       CAST('2026-10-16T12:34:56.1234567+03:00' AS datetimeoffset(7)) AS offset_time,
       CAST('922337203685477.5807' AS money) AS money_max,
       CAST('-922337203685477.5808' AS money) AS money_min,
       CAST('0.99999999999999999999999999999999999999' AS decimal(38, 38)) AS decimal_max_scale,
       CAST(N'汉字😀' AS nvarchar(16)) AS unicode_text,
       CAST(N'' AS nvarchar(16)) AS empty_text,
       CAST(NULL AS nvarchar(16)) AS null_text,
       CAST(0x00FF07 AS varbinary(3)) AS bytes;
