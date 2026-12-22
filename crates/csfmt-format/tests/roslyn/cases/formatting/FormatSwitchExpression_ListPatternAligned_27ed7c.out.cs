class C
{
    void M()
    {
        _ = Array.Empty<string>() switch
        {
            [{ } a, null] => 0,
            _ => 1,
        };
    }
}