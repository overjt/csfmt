class C
{
    void M()
    {
        _ = Array.Empty<string>() switch
        {
            [a, b] => 0,
            _ => 1,
        };
    }
}