class C
{
    void M()
    {
        _ = Array.Empty<string>() switch
        {
            [a, []] => 0,
            _ => 1,
        };
    }
}