INSERT INTO summary AS s (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET b.* = ROW(1), (c, d.*) = (SELECT 1, 2);
