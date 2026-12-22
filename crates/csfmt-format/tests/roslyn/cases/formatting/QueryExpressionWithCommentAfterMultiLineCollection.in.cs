class C
{
    void Method(string[] args)
    {
        var items =
            from item in GetCollection(
                args,
                moreArgs)
                // Test
            select item.Length;
    }
}