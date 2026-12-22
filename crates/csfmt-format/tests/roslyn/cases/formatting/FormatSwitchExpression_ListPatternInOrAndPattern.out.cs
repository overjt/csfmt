class C
{
    void M()
    {
        var x = "y" switch
        {
            ['a'] or "b" => 1,
            ['c'] or ['d'] => 2,
            ['e'] => 3,
            "f" or ['g'] => 4,
            "h" or "i" => 5,
            _ => 0,
        };
    }
}