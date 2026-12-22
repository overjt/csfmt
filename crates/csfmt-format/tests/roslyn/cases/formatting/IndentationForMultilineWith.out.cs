record C(int X)
{
    C M()
    {
        return this with
        {
            X = 1
        };
    }
}