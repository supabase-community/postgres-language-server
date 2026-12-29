-- The fix removes the whole array.
-- expect_lint/banDuplicateColumnAssignments
update u set tags = array[1, 2], tags = null;
