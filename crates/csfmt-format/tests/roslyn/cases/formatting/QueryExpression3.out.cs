class C
{
    int Method()
    {
        var q = from c in Get(1 +
                                2 +
                                3)
                from b in Get(1 +
                            2 +
                            3)
                select new { b, c };
    }
}