class C
{
    void M()
    {
        _ = Array.Empty<string>() switch
        {
            [var a, .., var b] => 0,
            _ => 1,
        };
    }
}