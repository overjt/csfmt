class C
{
    static object F()
    {
        object? o[] = null;
        object? x = null;
        object? y = null;
        return x ! ?? (y) ! ?? o[0] !;
    }
}