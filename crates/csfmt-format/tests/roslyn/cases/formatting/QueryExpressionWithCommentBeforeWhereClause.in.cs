class C
{
    void Method(string[] args)
    {
        var items =
            from item in args
                // Filter
            where item.Length > 0
            select item.Length;
    }
}