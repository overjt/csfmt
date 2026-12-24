class C
{
    void Method(string[] args, string[] otherArgs)
    {
        var items =
            from item in from x in args
                         from y in otherArgs
                         select x + y
                // Test
            select item.Length;
    }
}