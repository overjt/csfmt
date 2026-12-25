record InsertionPoint(int level)
{
    InsertionPoint Up()
    {
        return this with
        {
            level = level - 1,
        };
    }
}