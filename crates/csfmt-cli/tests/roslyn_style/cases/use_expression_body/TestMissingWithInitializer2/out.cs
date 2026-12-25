class C
{
    object Goo
    {
        get
        {
            return field ??= new();
        }
    } = new();
}