record C(int X)
{
    C M()
        => this with
        {
            X = 1,
        };
}