SELECT u.email,COUNT(*) AS shipped
FROM users u JOIN orders o ON o.user_id=u.id
WHERE o.status='shipped' GROUP BY u.email;
