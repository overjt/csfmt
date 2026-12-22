class C
{
    void Method(string[] args)
    {
        var items =
            from item in args
                // Comment 1
            where item.Length > 0
                // Comment 2
            select item.Length;
    }
}