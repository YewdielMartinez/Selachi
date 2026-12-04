-- users report
SELECT u.id, COUNT(*) AS total
FROM users u
JOIN orders o ON o.user_id = u.id
WHERE u.active = TRUE AND o.created_at > '2024-01-01'
GROUP BY u.id
ORDER BY total DESC
LIMIT 10;

CREATE TABLE items (
    id SERIAL PRIMARY KEY,
    name VARCHAR(100) NOT NULL
);
