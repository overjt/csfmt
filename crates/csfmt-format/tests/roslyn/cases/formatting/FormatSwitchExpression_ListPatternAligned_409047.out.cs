class C
{
    void M()
    {
        _ = Array.Empty<string>() switch
        {
            [..] => 0,
            _ => 1,
        };
    }
}