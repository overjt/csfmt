struct InsertionPoint
{
    int level;

    InsertionPoint Up()
    {
        return new InsertionPoint()
        {
            level = level - 1,
        };
    }
}